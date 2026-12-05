//! Choice-domain findings over effective facts and current form revisions.

use serde_json::json;

use super::{
    document_type_node, forms_named, forms_read, outline_items, reads_form, resolve, Applied,
    BTreeMap, BTreeSet, FormCheck, HashMap, Loaded, NamespaceToken, OperationPack, Payload,
    RuntimeError, Subject, Terms, Value, VerbRegistry,
};
use crate::frontier::form_fact_answers;

fn malformed(detail: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::Internal(format!("Forms choice projection: {detail}"))
}

impl OperationPack {
    pub(super) async fn choice_findings(
        &self,
        loaded: &Loaded,
        applied: &[Applied],
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Vec<Value>, RuntimeError> {
        let namespace = &loaded.type_namespace;
        let named = forms_named(applied);
        // Check the pinned type's whole population, including done and unasked units.
        let types: BTreeSet<&str> = loaded
            .step_types
            .values()
            .filter_map(|step| step.document_type.as_deref())
            .collect();
        let mut forms = BTreeSet::new();
        for document_type in types {
            let reply = document_type_node(registry, token, Some(namespace), document_type)
                .await?
                .ok_or_else(|| malformed(format!("document type {document_type} is not loaded")))?;
            let rows = reply["node"]["forms"].as_array().ok_or_else(|| {
                malformed(format!("document type {document_type} has no forms list"))
            })?;
            for row in rows {
                let form = row["form_id"]
                    .as_str()
                    .ok_or_else(|| malformed("document type form has no form_id"))?;
                if reads_form(&named, document_type, form) {
                    forms.insert(form.to_owned());
                }
            }
        }

        // Reuse the existing places walk, including broader fields and its current-revision
        // selector. It returns no place for a genuinely unknown field and propagates errors.
        let sought = applied
            .iter()
            .filter_map(|record| match &record.payload {
                Payload::Fact { field, .. } => Some((field.clone(), None)),
                _ => None,
            })
            .collect();
        let (places, _, _) = self
            .read_places(loaded, sought, &named, registry, token)
            .await?;
        for found in places.values() {
            for place in &found.places {
                for line in place["lines"].as_array().into_iter().flatten() {
                    if let Some(form) = line["form"].as_str() {
                        forms.insert(form.to_owned());
                    }
                }
            }
            for line in &found.stated_in_part {
                if let Some(form) = line["form"].as_str() {
                    forms.insert(form.to_owned());
                }
            }
        }
        if forms.is_empty() {
            return Ok(Vec::new());
        }
        let terms = Terms::from_reply(
            &forms_read(
                registry,
                token,
                "forms.terms",
                json!({"namespace": namespace}),
            )
            .await?,
        );
        let records: HashMap<i64, &Applied> = applied
            .iter()
            .map(|record| (record.sequence, record))
            .collect();
        let mut findings: BTreeMap<(i64, Option<u64>, String), Value> = BTreeMap::new();
        for form in forms {
            let (id, projection) = self
                .choice_form(loaded, &form, &terms, registry, token)
                .await?;
            let projected = form_fact_answers(&loaded.definition, applied, &projection, &id);
            let answers: Vec<&Value> = projected.iter().map(|(answer, _)| answer).collect();
            let reply = forms_read(
                registry,
                token,
                "forms.choice_findings",
                json!({"forms": [id], "answers": answers, "namespace": namespace}),
            )
            .await?;
            let rows = reply["findings"]
                .as_array()
                .ok_or_else(|| malformed("findings must be an array"))?;
            for row in rows {
                let index = row["answer"]
                    .as_u64()
                    .and_then(|index| usize::try_from(index).ok())
                    .ok_or_else(|| malformed("answer index must be an integer"))?;
                let (_, sequence) = projected
                    .get(index)
                    .ok_or_else(|| malformed("answer index is outside the projection"))?;
                let record = records
                    .get(sequence)
                    .ok_or_else(|| malformed("projected fact is absent"))?;
                let Payload::Fact {
                    value, identity, ..
                } = &record.payload
                else {
                    return Err(malformed("projected record is not a fact"));
                };
                let position = match row.get("position") {
                    Some(Value::Null) if !value.is_array() => None,
                    Some(position) if value.is_array() => Some(
                        position
                            .as_u64()
                            .ok_or_else(|| malformed("invalid member position"))?,
                    ),
                    _ => return Err(malformed("position does not match fact value")),
                };
                let member = if let Some(position) = position {
                    usize::try_from(position)
                        .ok()
                        .and_then(|position| value.as_array()?.get(position))
                        .ok_or_else(|| malformed("member position is outside the fact"))?
                } else {
                    value
                };
                if row.get("value") != Some(member) {
                    return Err(malformed("rejected value differs from its fact"));
                }
                let field = row["field"]
                    .as_str()
                    .ok_or_else(|| malformed("missing field"))?;
                let allowed = row["allowed"]
                    .as_array()
                    .filter(|values| values.iter().all(Value::is_string))
                    .ok_or_else(|| malformed("allowed must contain value names"))?;
                let lines = row["lines"]
                    .as_array()
                    .ok_or_else(|| malformed("lines must be an array"))?;
                if lines.is_empty() {
                    continue;
                }
                let finding = findings
                    .entry((*sequence, position, field.to_owned()))
                    .or_insert_with(|| {
                        let mut finding = json!({
                            "kind": "value_outside_domain", "field": field,
                            "fact": {"key": record.key, "sequence": record.sequence,
                                "observed_at": super::format_time(record.observed_us),
                                "recorded_by": record.recorded_by},
                            "value": member, "position": position, "allowed": allowed, "lines": [],
                        });
                        if let Some(identity) = identity {
                            finding["identity"] = json!(identity);
                        }
                        finding
                    });
                if finding["allowed"] != row["allowed"] {
                    return Err(malformed(format!(
                        "field {field} changed its allowed values during the read"
                    )));
                }
                let held = finding["lines"]
                    .as_array_mut()
                    .ok_or_else(|| malformed("merged finding has no lines array"))?;
                for line in lines {
                    if line["form"].as_str() != Some(form.as_str())
                        || !line
                            .get("revision")
                            .is_some_and(|value| value.is_string() || value.is_null())
                        || !line["line"].is_string()
                        || !line["item"].is_string()
                        || !line["asked"].is_boolean()
                    {
                        return Err(malformed("invalid line citation"));
                    }
                    if !held.iter().any(|previous| {
                        previous["form"] == line["form"]
                            && previous["revision"] == line["revision"]
                            && previous["line"] == line["line"]
                    }) {
                        held.push(line.clone());
                    }
                }
            }
        }
        Ok(findings.into_values().collect())
    }

    async fn choice_form(
        &self,
        loaded: &Loaded,
        form: &str,
        terms: &Terms,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<(String, FormCheck), RuntimeError> {
        let namespace = &loaded.type_namespace;
        let declared = forms_read(
            registry,
            token,
            "forms.subjects",
            json!({"form": form, "namespace": namespace}),
        )
        .await?;
        let id = declared["form"]["id"]
            .as_str()
            .ok_or_else(|| malformed("current form has no id"))?;
        if declared["form"]["form_id"].as_str() != Some(form)
            || !declared["form"]
                .get("revision")
                .is_some_and(|revision| revision.is_string() || revision.is_null())
        {
            return Err(malformed(
                "current form has an invalid identity or revision",
            ));
        }
        let views = declared["subjects"]
            .as_array()
            .ok_or_else(|| malformed("current form has no subjects"))?;
        let subjects: Vec<Subject> = views.iter().filter_map(Subject::from_view).collect();
        let decisions = self
            .decisions_for(namespace, &loaded.definition.id, form)
            .await?;
        let resolution = resolve(&loaded.definition, terms, &subjects, &decisions);
        let node = forms_read(
            registry,
            token,
            "forms.neighbourhood",
            json!({"node": id, "namespace": namespace}),
        )
        .await?;
        let mut projection = FormCheck {
            form: form.to_owned(),
            revision: declared["form"]["revision"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            slots: resolution
                .subjects
                .iter()
                .filter_map(|view| {
                    Some((
                        view["subject"].as_str()?.to_owned(),
                        view["slot"].as_str().map(str::to_owned),
                    ))
                })
                .collect(),
            repeats: views
                .iter()
                .filter_map(|view| {
                    Some((view["id"].as_str()?.to_owned(), view["repeats"].as_u64()?))
                })
                .collect(),
            ..FormCheck::default()
        };
        outline_items(
            &node["outline"],
            &mut projection.items,
            &mut projection.printed,
        );
        Ok((id.to_owned(), projection))
    }
}
