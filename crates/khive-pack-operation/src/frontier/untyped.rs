//! Forms-derived frontier for an operation opened without a type.

use super::*;

type FieldIdentity = (String, Option<(String, String)>);

fn same_identity(a: &Identity, b: &Identity) -> bool {
    a.kind == b.kind && a.key == b.key
}

/// Forms identifies one-of groups by lowercase alphanumeric words.
fn group_key(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            word.chars()
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn bindings(records: &[Applied]) -> BTreeMap<String, Vec<Identity>> {
    let mut out: BTreeMap<String, Vec<Identity>> = BTreeMap::new();
    for record in records {
        if let Payload::Binding { slot, identity, .. } = &record.payload {
            let bound = out.entry(slot.clone()).or_default();
            if !bound.iter().any(|held| same_identity(held, identity)) {
                bound.push(identity.clone());
            }
        }
    }
    out
}

/// Answers selected-cut facts using the first-applying order of each repeating binding slot.
pub(crate) fn form_answers_untyped(
    records: &[Applied],
    check: &FormCheck,
    form: &str,
    field_ids: &HashMap<String, (String, String)>,
) -> Vec<Value> {
    let bound = bindings(records);
    let mut facts: BTreeMap<FieldIdentity, (String, &Value)> = BTreeMap::new();
    for record in records {
        if let Payload::Fact {
            field,
            value,
            identity,
        } = &record.payload
        {
            let (field_id, field_name) = field_ids
                .get(field)
                .cloned()
                .unwrap_or_else(|| (field.clone(), field.clone()));
            facts.insert(
                (
                    field_id,
                    identity
                        .as_ref()
                        .map(|id| (id.kind.clone(), id.key.clone())),
                ),
                (field_name, value),
            );
        }
    }
    let mut answers = Vec::new();
    for ((_, identity), (field, value)) in facts {
        let Some((kind, key)) = identity else {
            answers.push(json!({"field": field, "value": value}));
            continue;
        };
        for (subject, slot) in &check.slots {
            let Some(slot) = slot else { continue };
            let Some(row) = bound
                .get(slot)
                .and_then(|identities| {
                    identities
                        .iter()
                        .position(|id| id.kind == kind && id.key == key)
                })
                .map(|place| place as u64 + 1)
            else {
                continue;
            };
            if row <= check.printed_rows(subject, &field) {
                answers.push(json!({"subject": subject, "form": form, "field": field, "row": row, "value": value}));
            }
        }
    }
    answers
}

#[derive(Default)]
struct Counts {
    rule: u64,
    slot_unbound: u64,
    subject_unresolved: u64,
    line_without_field: u64,
    row_unbound: u64,
    optional: u64,
    no_necessity: u64,
    issuer_unresolved: Vec<Value>,
    issuer_waiting: u64,
    seen: HashSet<(String, String, String)>,
}

fn subject_slot<'a>(
    check: &'a FormCheck,
    subject: Option<&str>,
    bound: &'a BTreeMap<String, Vec<Identity>>,
) -> Result<Option<(&'a str, &'a [Identity])>, &'static str> {
    let Some(subject) = subject else {
        return Ok(None);
    };
    let Some(Some(slot)) = check.slot_of(subject) else {
        return Err("subject_unresolved");
    };
    let Some(identities) = bound.get(slot).filter(|identities| !identities.is_empty()) else {
        return Err("slot_unbound");
    };
    Ok(Some((slot, identities)))
}

fn count_wait(counts: &mut Counts, reason: &str) {
    match reason {
        "subject_unresolved" => counts.subject_unresolved += 1,
        "slot_unbound" => counts.slot_unbound += 1,
        "row_unbound" => counts.row_unbound += 1,
        _ => {}
    }
}

fn count_value_line(counts: &mut Counts, check: &FormCheck, line: &str, reason: &str) {
    if !counts
        .seen
        .insert((check.form.clone(), check.revision.clone(), line.to_owned()))
    {
        return;
    }
    if reason == "line_without_field" {
        counts.line_without_field += 1;
    } else {
        count_wait(counts, reason);
    }
}

fn value_supplier(
    check: &FormCheck,
    line: &Value,
    own: Option<(&str, Option<&Identity>)>,
) -> Value {
    let Some(subject) = line["known_to"]
        .as_str()
        .or_else(|| line["filled_by"].as_str())
    else {
        return Value::Null;
    };
    let Some(Some(slot)) = check.slot_of(subject) else {
        return json!({"subject": subject});
    };
    match own {
        Some((name, Some(identity))) if name == slot => json!({"slot": slot, "identity": identity}),
        _ => json!({"slot": slot}),
    }
}

fn value_items(
    check: &FormCheck,
    bound: &BTreeMap<String, Vec<Identity>>,
    counts: &mut Counts,
) -> Result<Vec<Value>, String> {
    let mut items = Vec::new();
    counts.rule += check.not_asked;
    for finding in &check.findings {
        let mut printed: Vec<&Value> = match finding["kind"].as_str() {
            Some("missing") => finding["lines"].as_array().into_iter().flatten().collect(),
            Some("line_without_field") => vec![&finding["line"]],
            _ => continue,
        };
        // forms.check groups by answer slot; lines from interleaved slots can
        // arrive out of print order even within one one_of group.
        if finding["group"].is_string() {
            printed.sort_by_key(|line| {
                line["id"]
                    .as_str()
                    .and_then(|id| check.printed.get(id))
                    .copied()
                    .unwrap_or(usize::MAX)
            });
        }
        let ids: Vec<&str> = printed
            .iter()
            .filter_map(|line| line["id"].as_str())
            .collect();
        let Some(first) = ids.first().and_then(|id| check.items.get(*id)) else {
            continue;
        };
        let group = finding["group"].as_str();
        let subjects: BTreeSet<Option<&str>> = ids
            .iter()
            .filter_map(|id| check.items.get(*id))
            .map(|item| item["about"].as_str())
            .collect();
        let subject = if group.is_some() {
            (subjects.len() == 1)
                .then(|| subjects.iter().next().copied().flatten())
                .flatten()
        } else {
            finding["subject"].as_str().or(first["about"].as_str())
        };
        if group.is_some() && subjects.len() > 1 {
            let candidates: Vec<_> = ids
                .iter()
                .filter_map(|id| check.items.get(*id))
                .map(|item| subject_slot(check, item["about"].as_str(), bound))
                .collect();
            if candidates.iter().all(Result::is_err) {
                if let Some(Err(reason)) = candidates.first() {
                    if let Some(id) = ids.first() {
                        count_value_line(counts, check, id, reason);
                    }
                }
                continue;
            }
        }
        let placed = match subject_slot(check, subject, bound) {
            Ok(placed) => placed,
            Err(reason) => {
                if group.is_some() {
                    if let Some(id) = ids.first() {
                        count_value_line(counts, check, id, reason);
                    }
                } else {
                    for id in &ids {
                        count_value_line(counts, check, id, reason);
                    }
                }
                continue;
            }
        };
        if finding["kind"] == "line_without_field" {
            for id in &ids {
                count_value_line(counts, check, id, "line_without_field");
            }
            continue;
        }
        let necessity = match finding["necessity"].as_str() {
            Some(necessity @ ("required" | "at_least_one_row" | "one_of")) => necessity,
            _ => {
                return Err(format!(
                    "forms.check of {} gave a missing finding without a valid necessity",
                    check.form
                ))
            }
        };
        if (necessity == "one_of") != group.is_some() {
            return Err(format!(
                "forms.check of {} gave inconsistent necessity and group",
                check.form
            ));
        }
        let row = finding["row"].as_u64();
        let identity = match placed {
            Some((_, identities)) if group.is_none() && necessity != "at_least_one_row" => {
                match row {
                    Some(row) if row > 0 => match identities.get((row - 1) as usize) {
                        Some(identity) => Some(identity),
                        None => {
                            for id in &ids {
                                count_value_line(counts, check, id, "row_unbound");
                            }
                            continue;
                        }
                    },
                    Some(_) => {
                        for id in &ids {
                            count_value_line(counts, check, id, "row_unbound");
                        }
                        continue;
                    }
                    None => identities.first(),
                }
            }
            _ => None,
        };
        let slot = placed.map(|(slot, _)| slot);
        let field = if group.is_some() {
            Value::Null
        } else if finding["field"].is_string() {
            finding["field"].clone()
        } else {
            first["field"].clone()
        };
        if group.is_none() && !field.is_string() {
            return Err(format!(
                "forms.check of {} listed a missing value without a field",
                check.form
            ));
        }
        let line_state = if group.is_some() {
            &first["state"]
        } else {
            &finding["state"]
        };
        let mut line = json!({"form": check.form, "revision": check.revision, "items": printed, "necessity": necessity});
        if let Some(row) = row {
            line["row"] = json!(row);
        }
        if let Some(group) = group {
            line["group"] = json!(group);
        }
        if !line_state.is_null() {
            line["state"] = line_state.clone();
        }
        let supplier = value_supplier(check, first, slot.map(|slot| (slot, identity)));
        let mut item = json!({"kind": "value_missing", "field": field, "line": line, "subject": subject, "slot": slot, "steps": [], "supplier": supplier, "places": [], "stated_in_part": [], "depth": 0});
        if let Some(identity) = identity {
            item["identity"] = json!(identity);
        }
        if group.is_some() {
            let alternatives: Vec<Value> = printed.iter().filter_map(|printed| {
                let id = printed["id"].as_str()?;
                let outline = check.items.get(id)?;
                let alternative_subject = outline["about"].as_str();
                let alternative_slot = alternative_subject.and_then(|subject| check.slot_of(subject)).and_then(Option::as_deref);
                let waiting = subject_slot(check, alternative_subject, bound).err().map(|reason| json!({"reason":reason})).unwrap_or(Value::Null);
                Some(json!({
                    "field": outline["field"],
                    "value": outline["value"],
                    "subject": alternative_subject,
                    "slot": alternative_slot,
                    "waiting": waiting,
                    "supplier": value_supplier(check, outline, alternative_slot.map(|slot| (slot, identity))),
                    "line": {"form": check.form, "revision": check.revision, "id": id, "item": printed["label"]},
                    "places": [], "stated_in_part": []
                }))
            }).collect();
            let common = |key: &str| {
                alternatives
                    .first()
                    .map(|first| first[key].clone())
                    .filter(|value| {
                        alternatives
                            .iter()
                            .all(|alternative| alternative[key] == *value)
                    })
                    .unwrap_or(Value::Null)
            };
            item["slot"] = common("slot");
            item["supplier"] = common("supplier");
            item["alternatives"] = json!(alternatives);
        }
        items.push(item);
    }
    Ok(items)
}

struct Candidate<'a> {
    line: &'a RequiringLine,
    subject: Option<&'a str>,
}

fn document_line(line: &RequiringLine) -> Value {
    let mut view = json!({"form": line.form, "revision": line.revision, "id": line.line, "item": line.item, "necessity": line.necessity});
    if let Some(group) = &line.group {
        view["group"] = json!(group);
    }
    view
}

fn document_supplier(requiring: &Requiring, document_type: &str) -> Value {
    json!({"issuer_class": requiring.issuer_classes.get(document_type).cloned().flatten()})
}

/// Forms items and counters, independent of the typed operation's step graph.
pub(crate) fn evaluate_untyped(
    requiring: &Requiring,
    records: &[Applied],
    group_by: GroupBy,
) -> Result<Value, String> {
    let bound = bindings(records);
    let voided: HashSet<&str> = records
        .iter()
        .filter_map(|record| match &record.payload {
            Payload::Observation {
                about: Some(keys), ..
            } => Some(keys.iter().map(String::as_str)),
            _ => None,
        })
        .flatten()
        .collect();
    let documents: Vec<&Applied> = records
        .iter()
        .filter(|record| {
            matches!(record.payload, Payload::Document { .. })
                && !voided.contains(record.key.as_str())
        })
        .collect();
    let mut counts = Counts::default();
    let mut items = Vec::new();
    let mut seen_lines: HashSet<(String, String, String)> = HashSet::new();
    for check in &requiring.checks {
        items.extend(value_items(check, &bound, &mut counts)?);
        let mut groups: BTreeMap<(String, Option<String>), Vec<Candidate<'_>>> = BTreeMap::new();
        let mut single: Vec<Candidate<'_>> = Vec::new();
        for entry in &check.requiring {
            let line_id = entry["line"].as_str().ok_or_else(|| {
                format!(
                    "forms.check of {} gave a requiring line without an id",
                    check.form
                )
            })?;
            if !seen_lines.insert((
                check.form.clone(),
                check.revision.clone(),
                line_id.to_owned(),
            )) {
                continue;
            }
            let Some(line) = requiring.lines.values().flatten().find(|line| {
                line.form == check.form && line.revision == check.revision && line.line == line_id
            }) else {
                return Err(format!("forms.check of {} gave a requiring line not listed by its document type: {line_id}", check.form));
            };
            if entry["asked"].as_bool() == Some(false) {
                counts.rule += 1;
                continue;
            }
            let subject = entry["about"].as_str();
            match line.necessity.as_deref() {
                Some("optional") => {
                    // An untyped issuer cannot be checked, so no present document is
                    // known to meet even a line that owes no document.
                    counts.optional += 1;
                    continue;
                }
                None | Some("not_stated") => {
                    counts.no_necessity += 1;
                    continue;
                }
                Some("required" | "at_least_one_row" | "one_of") => {}
                Some(other) => return Err(format!("unknown requiring necessity {other:?}")),
            }
            let candidate = Candidate { line, subject };
            if let Some(group) = line
                .group
                .as_ref()
                .filter(|_| line.necessity.as_deref() == Some("one_of"))
            {
                groups
                    .entry((group_key(group), subject.map(crate::definition::fold)))
                    .or_default()
                    .push(candidate);
            } else {
                single.push(candidate);
            }
        }
        for mut candidates in single
            .into_iter()
            .map(|one| vec![one])
            .chain(groups.into_values())
        {
            candidates.sort_by_key(|candidate| {
                check
                    .printed
                    .get(&candidate.line.line)
                    .copied()
                    .unwrap_or(usize::MAX)
            });
            let printed_group = candidates.first().and_then(|candidate| {
                (candidate.line.necessity.as_deref() == Some("one_of"))
                    .then(|| candidate.line.group.clone())
                    .flatten()
            });
            let mut eligible = Vec::new();
            let mut waiting = Vec::new();
            for candidate in candidates {
                match subject_slot(check, candidate.subject, &bound) {
                    Ok(_) => eligible.push(candidate),
                    Err(reason) => waiting.push(reason),
                }
            }
            if eligible.is_empty() {
                if let Some(reason) = waiting.first() {
                    count_wait(&mut counts, reason);
                }
                continue;
            }
            for reason in waiting {
                count_wait(&mut counts, reason);
            }
            eligible.sort_by_key(|candidate| {
                check
                    .printed
                    .get(&candidate.line.line)
                    .copied()
                    .unwrap_or(usize::MAX)
            });
            let mut unclear = Vec::new();
            for candidate in &eligible {
                for record in &documents {
                    if let Payload::Document {
                        document_type,
                        issued_by,
                        ..
                    } = &record.payload
                    {
                        if document_type == &candidate.line.document_type {
                            unclear.push(json!({"sequence": record.sequence, "issued_by": issued_by, "recorded_by": record.recorded_by, "issuer_class": requiring.issuer_classes.get(document_type).cloned().flatten(), "document_type": document_type, "form": candidate.line.form, "revision": candidate.line.revision, "line": candidate.line.line, "subject": candidate.subject, "group": candidate.line.group}));
                        }
                    }
                }
            }
            if !unclear.is_empty() {
                counts.issuer_waiting += 1;
                counts.issuer_unresolved.extend(unclear);
                continue;
            }
            let first = eligible[0].line;
            let mut line = document_line(first);
            if first.necessity.as_deref() == Some("one_of") && first.group.is_some() {
                if let Some(group) = printed_group {
                    line["group"] = json!(group);
                }
                line["members"] = json!(eligible.iter().map(|candidate| json!({"id": candidate.line.line, "item": candidate.line.item, "document_type": candidate.line.document_type, "supplier": document_supplier(requiring, &candidate.line.document_type)})).collect::<Vec<_>>());
            }
            items.push(json!({"kind": "document_missing", "document_type": first.document_type, "line": line, "subject": eligible[0].subject, "steps": [], "supplier": document_supplier(requiring, &first.document_type), "depth": 0}));
        }
    }
    let mut groups: Vec<(Value, Vec<Value>)> = Vec::new();
    for item in &items {
        let suppliers: Vec<&Value> = if let Some(alternatives) = item["alternatives"].as_array() {
            alternatives
                .iter()
                .filter(|alternative| alternative["waiting"].is_null())
                .map(|alternative| &alternative["supplier"])
                .collect()
        } else {
            item["line"]["members"]
                .as_array()
                .map(|members| members.iter().map(|member| &member["supplier"]).collect())
                .unwrap_or_else(|| vec![&item["supplier"]])
        };
        let mut seen = Vec::new();
        for supplier in suppliers {
            let key = match group_by {
                GroupBy::By if supplier.get("slot").is_some() => json!({"slot": supplier["slot"]}),
                _ => supplier.clone(),
            };
            if seen.contains(&key) {
                continue;
            }
            seen.push(key.clone());
            if let Some((_, members)) = groups.iter_mut().find(|(held, _)| *held == key) {
                members.push(item.clone());
            } else {
                groups.push((key, vec![item.clone()]));
            }
        }
    }
    Ok(json!({
        "complete": null, "outcome_step": null, "items": items,
        "groups": groups.into_iter().map(|(supplier, items)| json!({"supplier": supplier, "items": items})).collect::<Vec<_>>(),
        "not_asked": {"count": 0, "steps": []},
        "lines_not_asked": {"rule": counts.rule, "optional_slot_unbound": 0},
        "lines_not_owed": {"optional": counts.optional, "no_necessity": counts.no_necessity},
        "lines_waiting": {"slot_unbound": counts.slot_unbound, "subject_unresolved": counts.subject_unresolved, "line_without_field": counts.line_without_field, "row_unbound": counts.row_unbound, "issuer_unresolved": counts.issuer_waiting},
        "issuer_unresolved": counts.issuer_unresolved,
        "steps": [],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applied(sequence: i64, key: &str, payload: Payload) -> Applied {
        Applied {
            sequence,
            observed_us: sequence,
            key: key.to_owned(),
            recorded_by: Some("recorder".to_owned()),
            payload,
        }
    }

    fn requiring() -> Requiring {
        let line = RequiringLine {
            form: "form-a".to_owned(),
            revision: "v1".to_owned(),
            line: "line-1".to_owned(),
            item: "proof".to_owned(),
            document_type: "proof".to_owned(),
            necessity: Some("required".to_owned()),
            group: None,
        };
        let check = FormCheck {
            form: "form-a".to_owned(),
            revision: "v1".to_owned(),
            requiring: vec![json!({"line": "line-1", "asked": true})],
            ..FormCheck::default()
        };
        Requiring {
            lines: HashMap::from([("form-a".to_owned(), vec![line])]),
            issuer_classes: HashMap::from([("proof".to_owned(), Some("agency".to_owned()))]),
            checks: vec![check],
            ..Requiring::default()
        }
    }

    fn document() -> Applied {
        applied(
            1,
            "doc-1",
            Payload::Document {
                document_type: "proof".to_owned(),
                reference: "ref".to_owned(),
                digest: "digest".to_owned(),
                issued_by: None,
                issued_on: None,
                form: Some("form-a".to_owned()),
                revision: Some("old".to_owned()),
            },
        )
    }

    #[test]
    fn absent_present_and_sent_back_documents_are_distinct() {
        let requiring = requiring();
        let absent = evaluate_untyped(&requiring, &[], GroupBy::Supplier).unwrap();
        assert_eq!(absent["items"][0]["kind"], "document_missing");
        assert_eq!(absent["items"][0]["supplier"]["issuer_class"], "agency");
        let present = evaluate_untyped(&requiring, &[document()], GroupBy::Supplier).unwrap();
        assert_eq!(present["items"].as_array().unwrap().len(), 0);
        assert_eq!(present["issuer_unresolved"][0]["sequence"], 1);
        assert_eq!(present["issuer_unresolved"][0]["line"], "line-1");
        let sent_back = applied(
            2,
            "obs-1",
            Payload::Observation {
                word: "returned".to_owned(),
                producer: "office".to_owned(),
                identity: None,
                by: None,
                check: None,
                text: None,
                about: Some(vec!["doc-1".to_owned()]),
            },
        );
        let voided =
            evaluate_untyped(&requiring, &[document(), sent_back], GroupBy::Supplier).unwrap();
        assert_eq!(voided["items"][0]["kind"], "document_missing");
        assert_eq!(voided["issuer_unresolved"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn one_of_groups_keep_subjects_distinct() {
        let mut requiring = requiring();
        let lines = requiring.lines.get_mut("form-a").unwrap();
        lines[0].necessity = Some("one_of".into());
        lines[0].group = Some("g".into());
        let mut second = lines[0].clone();
        second.line = "line-2".into();
        second.document_type = "letter".into();
        lines.push(second);
        requiring.checks[0].requiring = vec![
            json!({"line":"line-1", "asked":true, "about":"one"}),
            json!({"line":"line-2", "asked":true, "about":"two"}),
        ];
        requiring.checks[0].slots = vec![
            ("one".into(), Some("one".into())),
            ("two".into(), Some("two".into())),
        ];
        let bind = |seq, slot: &str| {
            applied(
                seq,
                slot,
                Payload::Binding {
                    slot: slot.into(),
                    identity: Identity {
                        kind: "person".into(),
                        key: slot.into(),
                        label: None,
                        entity_id: None,
                    },
                    role: Some(slot.into()),
                    qualifier: None,
                },
            )
        };
        let reply = evaluate_untyped(
            &requiring,
            &[bind(1, "one"), bind(2, "two")],
            GroupBy::Supplier,
        )
        .unwrap();
        let items = reply["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{reply}");
        assert!(items.iter().any(|item| item["subject"] == "one"));
        assert!(items.iter().any(|item| item["subject"] == "two"));
        assert!(items
            .iter()
            .all(|item| item["line"]["members"].as_array().unwrap().len() == 1));
    }

    #[test]
    fn same_label_document_lines_keep_distinct_line_ids() {
        let mut requiring = requiring();
        let lines = requiring.lines.get_mut("form-a").unwrap();
        let mut second = lines[0].clone();
        second.line = "line-2".into();
        lines.push(second);
        requiring.checks[0]
            .requiring
            .push(json!({"line":"line-2", "asked":true}));
        let reply = evaluate_untyped(&requiring, &[], GroupBy::Supplier).unwrap();
        let items = reply["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{reply}");
        assert_eq!(
            items[0]["line"]["item"], items[1]["line"]["item"],
            "{reply}"
        );
        assert_ne!(items[0]["line"]["id"], items[1]["line"]["id"], "{reply}");
    }

    #[test]
    fn issuer_evidence_counts_lines_not_documents() {
        let mut requiring = requiring();
        let mut second_document = document();
        second_document.sequence = 2;
        second_document.key = "doc-2".to_owned();
        let two_documents = evaluate_untyped(
            &requiring,
            &[document(), second_document],
            GroupBy::Supplier,
        )
        .unwrap();
        assert_eq!(two_documents["lines_waiting"]["issuer_unresolved"], 1);
        assert_eq!(
            two_documents["issuer_unresolved"].as_array().unwrap().len(),
            2
        );
        assert_eq!(
            two_documents["issuer_unresolved"][0]["recorded_by"],
            "recorder"
        );
        assert!(two_documents["issuer_unresolved"][0]["issued_by"].is_null());
        let lines = requiring.lines.get_mut("form-a").unwrap();
        let mut second_line = lines[0].clone();
        second_line.line = "line-2".to_owned();
        second_line.item = "other proof".to_owned();
        lines.push(second_line);
        requiring.checks[0]
            .requiring
            .push(json!({"line": "line-2", "asked": true}));
        let two_lines = evaluate_untyped(&requiring, &[document()], GroupBy::Supplier).unwrap();
        assert_eq!(two_lines["lines_waiting"]["issuer_unresolved"], 2);
        assert_eq!(two_lines["issuer_unresolved"].as_array().unwrap().len(), 2);
        assert_eq!(two_lines["issuer_unresolved"][0]["line"], "line-1");
        assert_eq!(two_lines["issuer_unresolved"][1]["line"], "line-2");
    }

    #[test]
    fn one_of_is_one_missing_item_and_a_present_member_waits() {
        let mut requiring = requiring();
        let lines = requiring.lines.get_mut("form-a").unwrap();
        lines[0].necessity = Some("one_of".to_owned());
        lines[0].group = Some("alternatives".to_owned());
        let mut second = lines[0].clone();
        second.line = "line-2".to_owned();
        second.item = "letter".to_owned();
        second.document_type = "letter".to_owned();
        lines.push(second);
        requiring.checks[0]
            .requiring
            .push(json!({"line": "line-2", "asked": true}));
        requiring.checks[0].printed =
            HashMap::from([("line-1".to_owned(), 0), ("line-2".to_owned(), 1)]);
        requiring
            .issuer_classes
            .insert("letter".to_owned(), Some("agency".to_owned()));
        let absent = evaluate_untyped(&requiring, &[], GroupBy::Supplier).unwrap();
        assert_eq!(absent["items"].as_array().unwrap().len(), 1);
        assert_eq!(
            absent["items"][0]["line"]["members"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let present = evaluate_untyped(&requiring, &[document()], GroupBy::Supplier).unwrap();
        assert!(present["items"].as_array().unwrap().is_empty());
        assert_eq!(present["issuer_unresolved"][0]["sequence"], 1);
    }

    #[test]
    fn repeated_unbound_rows_are_counted_once_per_printed_line() {
        let mut requiring = Requiring::default();
        requiring.checks.push(FormCheck {
            form: "f".into(), revision: "r".into(),
            slots: vec![("owner".into(), Some("owner".into()))],
            items: HashMap::from([("line".into(), json!({"about":"owner", "field":"name", "necessity":"required"}))]),
            findings: vec![
                json!({"kind":"missing", "necessity":"required", "field":"name", "subject":"owner", "row":2, "lines":[{"id":"line"}]}),
                json!({"kind":"missing", "necessity":"required", "field":"name", "subject":"owner", "row":3, "lines":[{"id":"line"}]}),
            ],
            ..FormCheck::default()
        });
        let binding = applied(
            1,
            "b",
            Payload::Binding {
                slot: "owner".into(),
                identity: Identity {
                    kind: "person".into(),
                    key: "a".into(),
                    label: None,
                    entity_id: None,
                },
                role: Some("owner".into()),
                qualifier: None,
            },
        );
        let reply = evaluate_untyped(&requiring, &[binding], GroupBy::Supplier).unwrap();
        assert_eq!(reply["lines_waiting"]["row_unbound"], 1, "{reply}");
    }

    #[test]
    fn one_of_waiting_is_counted_separately_for_each_subject() {
        let mut requiring = requiring();
        let lines = requiring.lines.get_mut("form-a").unwrap();
        lines[0].necessity = Some("one_of".into());
        lines[0].group = Some("g".into());
        let mut first_printed = lines[0].clone();
        first_printed.line = "line-2".into();
        lines.push(first_printed);
        requiring.checks[0].requiring = vec![
            json!({"line":"line-1", "asked":true, "about":"unresolved"}),
            json!({"line":"line-2", "asked":true, "about":"unbound"}),
        ];
        requiring.checks[0].slots = vec![
            ("unresolved".into(), None),
            ("unbound".into(), Some("office".into())),
        ];
        requiring.checks[0].printed = HashMap::from([("line-1".into(), 1), ("line-2".into(), 0)]);
        let reply = evaluate_untyped(&requiring, &[], GroupBy::Supplier).unwrap();
        assert_eq!(reply["lines_waiting"]["slot_unbound"], 1, "{reply}");
        assert_eq!(reply["lines_waiting"]["subject_unresolved"], 1, "{reply}");
    }

    #[test]
    fn a_missing_value_without_field_is_an_error() {
        let mut requiring = Requiring::default();
        requiring.checks.push(FormCheck {
            form: "f".into(),
            revision: "r".into(),
            items: HashMap::from([("line".into(), json!({"necessity":"required"}))]),
            findings: vec![
                json!({"kind":"missing", "necessity":"required", "lines":[{"id":"line"}]}),
            ],
            ..FormCheck::default()
        });
        assert!(evaluate_untyped(&requiring, &[], GroupBy::Supplier).is_err());
    }

    #[test]
    fn missing_value_group_preserves_each_field_as_an_alternative() {
        let mut requiring = Requiring::default();
        requiring.checks.push(FormCheck {
            form:"f".into(), revision:"r".into(),
            items:HashMap::from([
                ("one".into(),json!({"field":"first", "label":"First"})),
                ("two".into(),json!({"field":"second", "label":"Second"})),
            ]),
            findings:vec![json!({"kind":"missing", "necessity":"one_of", "group":"g", "lines":[{"id":"one", "label":"First"},{"id":"two", "label":"Second"}]})],
            ..FormCheck::default()
        });
        let reply = evaluate_untyped(&requiring, &[], GroupBy::Supplier).unwrap();
        assert_eq!(reply["items"][0]["field"], Value::Null, "{reply}");
        assert_eq!(
            reply["items"][0]["alternatives"][0]["field"], "first",
            "{reply}"
        );
        assert_eq!(
            reply["items"][0]["alternatives"][1]["field"], "second",
            "{reply}"
        );
    }

    #[test]
    fn value_group_uses_printed_order_not_answer_slot_order() {
        let mut requiring = Requiring::default();
        requiring.checks.push(FormCheck {
            form:"f".into(), revision:"r".into(),
            items:HashMap::from([
                ("a".into(),json!({"field":"first", "label":"A"})),
                ("b".into(),json!({"field":"second", "label":"B"})),
                ("c".into(),json!({"field":"first", "label":"C"})),
            ]),
            printed:HashMap::from([("a".into(),0), ("b".into(),1), ("c".into(),2)]),
            findings:vec![json!({"kind":"missing", "necessity":"one_of", "group":"g", "lines":[{"id":"a", "label":"A"},{"id":"c", "label":"C"},{"id":"b", "label":"B"}]})],
            ..FormCheck::default()
        });
        let reply = evaluate_untyped(&requiring, &[], GroupBy::Supplier).unwrap();
        let labels: Vec<&str> = reply["items"][0]["alternatives"]
            .as_array()
            .unwrap()
            .iter()
            .map(|alt| alt["line"]["item"].as_str().unwrap())
            .collect();
        assert_eq!(labels, ["A", "B", "C"], "{reply}");
    }

    #[test]
    fn all_waiting_value_group_uses_first_printed_reason() {
        let mut requiring = Requiring::default();
        requiring.checks.push(FormCheck {
            form:"f".into(), revision:"r".into(),
            slots:vec![("one".into(),Some("one".into())), ("two".into(),None)],
            items:HashMap::from([
                ("a".into(),json!({"field":"first", "about":"one"})),
                ("b".into(),json!({"field":"second", "about":"two"})),
                ("c".into(),json!({"field":"first", "about":"two"})),
            ]),
            printed:HashMap::from([("a".into(),0), ("b".into(),1), ("c".into(),2)]),
            findings:vec![json!({"kind":"missing", "necessity":"one_of", "group":"g", "lines":[{"id":"c"},{"id":"b"},{"id":"a"}]})],
            ..FormCheck::default()
        });
        let reply = evaluate_untyped(&requiring, &[], GroupBy::Supplier).unwrap();
        assert_eq!(reply["lines_waiting"]["slot_unbound"], 1, "{reply}");
        assert_eq!(reply["lines_waiting"]["subject_unresolved"], 0, "{reply}");
        assert!(reply["items"].as_array().unwrap().is_empty(), "{reply}");
    }

    #[test]
    fn value_group_waiting_members_are_not_supplier_groups() {
        let mut requiring = Requiring::default();
        requiring.checks.push(FormCheck {
            form:"f".into(), revision:"r".into(),
            slots:vec![("one".into(),Some("one".into())), ("two".into(),Some("two".into()))],
            items:HashMap::from([
                ("a".into(),json!({"field":"first", "about":"one", "filled_by":"one"})),
                ("b".into(),json!({"field":"second", "about":"two", "filled_by":"two"})),
            ]),
            findings:vec![json!({"kind":"missing", "necessity":"one_of", "group":"g", "lines":[{"id":"a", "label":"A"},{"id":"b", "label":"B"}]})],
            ..FormCheck::default()
        });
        let bind = |sequence, slot: &str| {
            applied(
                sequence,
                slot,
                Payload::Binding {
                    slot: slot.into(),
                    identity: Identity {
                        kind: "person".into(),
                        key: slot.into(),
                        label: None,
                        entity_id: None,
                    },
                    role: Some(slot.into()),
                    qualifier: None,
                },
            )
        };
        let waiting = evaluate_untyped(&requiring, &[], GroupBy::Supplier).unwrap();
        assert!(waiting["items"].as_array().unwrap().is_empty(), "{waiting}");
        assert_eq!(waiting["lines_waiting"]["slot_unbound"], 1, "{waiting}");
        let partial = evaluate_untyped(&requiring, &[bind(1, "two")], GroupBy::Supplier).unwrap();
        assert_eq!(partial["items"].as_array().unwrap().len(), 1, "{partial}");
        assert_eq!(
            partial["items"][0]["alternatives"]
                .as_array()
                .unwrap()
                .len(),
            2,
            "{partial}"
        );
        assert_eq!(
            partial["items"][0]["alternatives"][0]["waiting"]["reason"], "slot_unbound",
            "{partial}"
        );
        assert!(
            partial["items"][0]["alternatives"][1]["waiting"].is_null(),
            "{partial}"
        );
        assert!(
            partial["items"][0]["slot"].is_null() && partial["items"][0]["supplier"].is_null(),
            "{partial}"
        );
        assert_eq!(partial["lines_waiting"]["slot_unbound"], 0, "{partial}");
        assert_eq!(partial["groups"].as_array().unwrap().len(), 1, "{partial}");
        assert_eq!(partial["groups"][0]["supplier"]["slot"], "two", "{partial}");
        let both =
            evaluate_untyped(&requiring, &[bind(1, "one"), bind(2, "two")], GroupBy::Via).unwrap();
        assert_eq!(both["groups"].as_array().unwrap().len(), 2, "{both}");
    }

    #[test]
    fn effective_required_necessity_attributes_the_missing_row() {
        let identity = Identity {
            kind: "person".into(),
            key: "a".into(),
            label: None,
            entity_id: None,
        };
        let record = applied(
            1,
            "b",
            Payload::Binding {
                slot: "owner".into(),
                identity: identity.clone(),
                role: Some("owner".into()),
                qualifier: None,
            },
        );
        let mut requiring = Requiring::default();
        requiring.checks.push(FormCheck {
            form:"f".into(), revision:"r".into(), slots:vec![("owner".into(),Some("owner".into()))],
            items:HashMap::from([("line".into(),json!({"about":"owner", "field":"name", "necessity":"optional"}))]),
            findings:vec![json!({"kind":"missing", "necessity":"required", "field":"name", "subject":"owner", "row":1, "lines":[{"id":"line"}]})],
            ..FormCheck::default()
        });
        let reply = evaluate_untyped(&requiring, &[record], GroupBy::Supplier).unwrap();
        assert_eq!(
            reply["items"][0]["line"]["necessity"], "required",
            "{reply}"
        );
        assert_eq!(reply["items"][0]["identity"]["key"], "a", "{reply}");
    }

    #[test]
    fn latest_fact_wins_across_aliases_for_the_same_field_identity() {
        let records = vec![
            applied(
                1,
                "old",
                Payload::Fact {
                    field: "Full name".into(),
                    value: json!("old"),
                    identity: None,
                },
            ),
            applied(
                2,
                "new",
                Payload::Fact {
                    field: "name alias".into(),
                    value: json!("new"),
                    identity: None,
                },
            ),
        ];
        let field_ids = HashMap::from([
            ("Full name".into(), ("field-id".into(), "Full name".into())),
            ("name alias".into(), ("field-id".into(), "Full name".into())),
        ]);
        let answers = form_answers_untyped(&records, &FormCheck::default(), "form", &field_ids);
        assert_eq!(answers, vec![json!({"field":"Full name","value":"new"})]);
    }

    #[test]
    fn optional_and_unstated_lines_remain_not_owed_with_present_document() {
        let mut requiring = requiring();
        requiring.lines.get_mut("form-a").unwrap()[0].necessity = Some("optional".into());
        let optional = evaluate_untyped(&requiring, &[document()], GroupBy::Supplier).unwrap();
        assert_eq!(optional["lines_not_owed"]["optional"], 1, "{optional}");
        requiring.lines.get_mut("form-a").unwrap()[0].necessity = None;
        let unstated = evaluate_untyped(&requiring, &[document()], GroupBy::Supplier).unwrap();
        assert_eq!(unstated["lines_not_owed"]["no_necessity"], 1, "{unstated}");
    }

    #[test]
    fn distinct_identity_pairs_do_not_collide_in_fact_answers() {
        let id = |kind: &str, key: &str| Identity {
            kind: kind.to_owned(),
            key: key.to_owned(),
            label: None,
            entity_id: None,
        };
        let first = id("person:a", "b");
        let second = id("person", "a:b");
        let records = vec![
            applied(
                1,
                "b1",
                Payload::Binding {
                    slot: "owner".to_owned(),
                    identity: first.clone(),
                    role: Some("owner".to_owned()),
                    qualifier: None,
                },
            ),
            applied(
                2,
                "b2",
                Payload::Binding {
                    slot: "owner".to_owned(),
                    identity: second.clone(),
                    role: Some("owner".to_owned()),
                    qualifier: None,
                },
            ),
            applied(
                3,
                "f1",
                Payload::Fact {
                    field: "name".to_owned(),
                    value: json!("first"),
                    identity: Some(first),
                },
            ),
            applied(
                4,
                "f2",
                Payload::Fact {
                    field: "name".to_owned(),
                    value: json!("second"),
                    identity: Some(second),
                },
            ),
        ];
        let check = FormCheck {
            slots: vec![("owner".to_owned(), Some("owner".to_owned()))],
            repeats: HashMap::from([("owner".to_owned(), 2)]),
            items: HashMap::from([(
                "line".to_owned(),
                json!({"about": "owner", "field": "name", "repeats": 2}),
            )]),
            ..FormCheck::default()
        };
        let answers = form_answers_untyped(&records, &check, "form-a", &HashMap::new());
        assert!(answers
            .iter()
            .any(|row| row["row"] == 1 && row["value"] == "first"));
        assert!(answers
            .iter()
            .any(|row| row["row"] == 2 && row["value"] == "second"));
    }
}
