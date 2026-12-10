//! Complete exact field lookup and its readable form scopes.

use std::collections::HashSet;

use khive_runtime::RuntimeError;
use khive_storage::Entity;
use khive_types::{Details, EdgeRelation, KhiveError};
use serde_json::{json, Value};
use uuid::Uuid;

use super::{params, Ctx};
use crate::store::{aliases, invalid, prop_text, Graph};
use crate::text::normalize;
use crate::vocab::{FIELD, FIELD_VALUE, FORM};
use crate::FIELDS_BUDGET_BYTES;

const MAX_UNSCOPED_FIELDS: usize = 1_000;
const MAX_FORM_SCOPES: usize = 1_000;

fn matching_field(field: &Entity, wording: &str) -> Option<Value> {
    let name_matches = !field.name.trim().is_empty() && normalize(&field.name) == wording;
    let mut matched = Vec::new();
    if name_matches {
        matched.push(field.name.clone());
    }
    for alias in aliases(field) {
        if !alias.trim().is_empty() && normalize(&alias) == wording && !matched.contains(&alias) {
            matched.push(alias);
        }
    }
    (!matched.is_empty()).then(|| {
        json!({
            "full_id": field.id.to_string(),
            "name": field.name,
            "matched_by": if name_matches { "name" } else { "alias" },
            "matched": matched,
        })
    })
}

fn fields_on_form(graph: &Graph, form: Uuid) -> HashSet<Uuid> {
    let mut fields = HashSet::new();
    for item in graph.items_in(form) {
        for target in graph.out(item, EdgeRelation::VariantOf) {
            if graph.is(target, FIELD) {
                fields.insert(target);
            } else if graph.is(target, FIELD_VALUE) {
                fields.extend(
                    graph
                        .incoming(target, EdgeRelation::Contains)
                        .into_iter()
                        .filter(|id| graph.is(*id, FIELD)),
                );
            }
        }
    }
    fields
}

fn complete(fields: Vec<Value>, scoped: bool) -> Result<Value, RuntimeError> {
    let bytes = serde_json::to_vec(&fields)
        .map_err(|error| invalid(format!("cannot encode fields: {error}")))?
        .len();
    if scoped && bytes > FIELDS_BUDGET_BYTES {
        return Err(KhiveError::invalid_input(format!(
            "forms_fields_budget_exceeded: {} fields exceed the {FIELDS_BUDGET_BYTES}-byte fields budget",
            fields.len()
        )).with_details(Details::new_owned([
            ("reason", "forms_fields_budget_exceeded".to_owned()),
            ("total", fields.len().to_string()),
            ("budget", FIELDS_BUDGET_BYTES.to_string()),
        ])).into());
    }
    Ok(json!({"complete": true, "count": fields.len(), "fields": fields}))
}

pub(crate) async fn fields(ctx: &Ctx<'_>, params: Value) -> Result<Value, RuntimeError> {
    let args = params::args(params)?;
    let text = args
        .get("text")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| invalid("text must be a non-empty string"))?;
    let form = match args.get("form") {
        None | Some(Value::Null) => None,
        Some(Value::String(form)) if !form.trim().is_empty() => Some(form.trim()),
        _ => return Err(invalid("form must be a non-empty string")),
    };
    let without_form = match args.get("without_form") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        _ => return Err(invalid("without_form must be true or false")),
    };
    if form.is_some() && without_form {
        return Err(invalid("give form or without_form, not both"));
    }

    let graph = Graph::load(ctx.runtime, ctx.token).await?;
    let wording = normalize(text);
    let mut matches: Vec<_> = graph
        .of_type(FIELD)
        .into_iter()
        .filter_map(|field| matching_field(field, &wording).map(|hit| (field, hit)))
        .collect();
    matches.sort_by(|(a, _), (b, _)| {
        normalize(&a.name)
            .cmp(&normalize(&b.name))
            .then(a.id.cmp(&b.id))
    });

    if let Some(form) = form {
        let selected = graph.find_form(form)?;
        let in_scope = fields_on_form(&graph, selected.id);
        return complete(
            matches
                .into_iter()
                .filter(|(field, _)| in_scope.contains(&field.id))
                .map(|(_, hit)| hit)
                .collect(),
            true,
        );
    }

    let values: Vec<_> = matches.iter().map(|(_, hit)| hit.clone()).collect();
    let encoded_bytes = serde_json::to_vec(&values)
        .map_err(|error| invalid(format!("cannot encode fields: {error}")))?
        .len();
    if !without_form && values.len() <= MAX_UNSCOPED_FIELDS && encoded_bytes <= FIELDS_BUDGET_BYTES
    {
        return complete(values, false);
    }

    let match_ids: HashSet<_> = matches.iter().map(|(field, _)| field.id).collect();
    let mut bound = HashSet::new();
    let mut scopes = Vec::new();
    for form in graph.of_type(FORM) {
        let ids = fields_on_form(&graph, form.id);
        let hits: HashSet<_> = ids.intersection(&match_ids).copied().collect();
        if hits.is_empty() {
            continue;
        }
        bound.extend(hits.iter().copied());
        if !without_form {
            let form_id = prop_text(form, "form_id")
                .ok_or_else(|| invalid("a matching form has no form_id"))?;
            let revision = prop_text(form, "revision")
                .ok_or_else(|| invalid("a matching form has no revision"))?;
            scopes.push((format!("{form_id}@{revision}"), form.id, hits.len()));
        }
    }
    if without_form {
        return complete(
            matches
                .into_iter()
                .filter(|(field, _)| !bound.contains(&field.id))
                .map(|(_, hit)| hit)
                .collect(),
            true,
        );
    }

    scopes.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let without = json!({"without_form": true, "count": match_ids.len() - bound.len()});
    let mut bytes = serde_json::to_vec(&without)
        .map_err(|error| invalid(format!("cannot encode scopes: {error}")))?
        .len()
        + 2;
    let total_scopes = scopes.len();
    let mut rows = Vec::new();
    for (key, id, count) in scopes {
        let row = json!({"form": id.to_string(), "form_key": key, "count": count});
        let row_bytes = serde_json::to_vec(&row)
            .map_err(|error| invalid(format!("cannot encode scope: {error}")))?
            .len()
            + 1;
        if rows.len() == MAX_FORM_SCOPES || bytes + row_bytes > FIELDS_BUDGET_BYTES {
            break;
        }
        bytes += row_bytes;
        rows.push(row);
    }
    let omitted = total_scopes - rows.len();
    rows.push(without);
    let mut reply = json!({"complete": false, "total": matches.len(), "scopes": rows});
    if omitted > 0 {
        reply["scopes_truncated"] = json!(omitted);
    }
    Ok(reply)
}
