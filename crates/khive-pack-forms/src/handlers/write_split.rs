//! forms.split: a wording that names two fields becomes a general field over the two.

use std::collections::HashMap;

use khive_runtime::RuntimeError;
use khive_types::EdgeRelation;
use serde_json::{json, Value};

use super::{
    alias_list, attempts, decision_note, item_of, map, params, refuse_bound, refuse_former_name,
    refuse_general, settle_pending, stage_field, Ctx, FieldSpec,
};
use crate::store::{
    aliases, invalid, label, prop_text, props, quoted_names, strings, wording_key, Graph, Writes,
};
use crate::text::normalize;
use crate::vocab::FIELD;

/// forms.split: the item's wording names a different field than the live
/// field of that name. One transaction, logged.
pub(crate) async fn split(ctx: &Ctx<'_>, params: Value) -> Result<Value, RuntimeError> {
    attempts(ctx, |graph| split_from(ctx, params.clone(), graph)).await
}

/// forms.split against `graph`, the namespace as read before the write.
pub(super) async fn split_from(
    ctx: &Ctx<'_>,
    params: Value,
    graph: Graph,
) -> Result<Value, RuntimeError> {
    let args = params::args(params)?;
    let field_spec_text = params::text(&args, "field")?;
    let item_spec_text = params::text(&args, "item")?;
    let existing_name = params::text(&args, "existing_name")?;
    let new_name = params::text(&args, "new_name")?;
    let new_definition = params::text(&args, "new_definition")?;
    let existing_definition = params::opt_text(&args, "existing_definition")?;
    let general_definition = params::opt_text(&args, "general_definition")?;

    let field = graph.find_field(&field_spec_text)?;
    refuse_general(&graph, field)?;
    let item = item_of(&graph, &item_spec_text)?;
    refuse_bound(&graph, item)?;

    // A field selector can be a UUID or the canonical name even when the
    // item's proposal matched an alias. Older unbound items may only carry
    // the pending wording or their printed label.
    let held_wordings = alias_list(&field.name, &aliases(field));
    let shared = [
        prop_text(item, "matched_field_wording"),
        prop_text(item, "field_pending"),
        Some(label(item)),
        Some(field_spec_text),
    ]
    .into_iter()
    .flatten()
    .find_map(|wording| {
        let folded = normalize(&wording);
        held_wordings
            .iter()
            .find(|held| normalize(held) == folded)
            .cloned()
    })
    .unwrap_or_else(|| field.name.clone());
    let shared_folded = normalize(&shared);
    let existing_folded = normalize(&existing_name);
    let new_folded = normalize(&new_name);
    if existing_folded == new_folded {
        return Err(invalid("existing_name and new_name must differ"));
    }
    if existing_folded == shared_folded || new_folded == shared_folded {
        return Err(invalid(format!(
            "the new names must differ from the shared wording \"{shared}\""
        )));
    }
    for (name, except) in [(&existing_name, Some(field.id)), (&new_name, None)] {
        let owners = graph.owners(name, except);
        if !owners.is_empty() {
            return Err(invalid(format!(
                "field_name_taken: \"{name}\" already names {}",
                quoted_names(&owners)
            )));
        }
        refuse_former_name(ctx, &graph, name, except).await?;
    }
    let others = graph.owners(&shared, Some(field.id));
    if !others.is_empty() {
        return Err(invalid(format!(
            "shared_wording_ambiguous: \"{shared}\" also names {}; resolve that first",
            quoted_names(&others)
        )));
    }
    let value_type = prop_text(field, "value_type").unwrap_or_else(|| "text".to_owned());
    let form = prop_text(item, "form_key").unwrap_or_default();
    let item_label = label(item);

    let mut writes = Writes::new(ctx.token);

    let mut properties = props(field);
    let mut kept = vec![existing_name.clone()];
    for alias in aliases(field) {
        let folded = normalize(&alias);
        if folded != shared_folded
            && folded != existing_folded
            && !kept.iter().any(|k| normalize(k) == folded)
        {
            kept.push(alias);
        }
    }
    properties.insert("aliases".to_owned(), json!(kept));
    let mut former = strings(properties.get("former_names"));
    let old_name = normalize(&field.name);
    if old_name != shared_folded && old_name != existing_folded {
        former.push(field.name.clone());
    }
    former.push(shared.clone());
    properties.insert("former_names".to_owned(), json!(former));
    if let Some(definition) = &existing_definition {
        properties.insert("definition".to_owned(), json!(definition));
    }
    writes.update_entity(field, Some(&existing_name), None, Some(properties))?;
    // A name with no word in it folds to nothing and claims nothing, as for a
    // new field.
    if !existing_folded.is_empty() {
        writes.add_key(field.id, wording_key(&existing_name));
    }

    let (narrow, _) = stage_field(
        &mut writes,
        &FieldSpec {
            name: new_name.clone(),
            definition: new_definition,
            value_type: value_type.clone(),
            aliases: Vec::new(),
            values: Vec::new(),
            exclusive: false,
            comparison: prop_text(field, "comparison"),
            known_as: Vec::new(),
            narrows: None,
            roles: Vec::new(),
        },
    )?;
    writes.link(item.id, EdgeRelation::VariantOf, narrow);
    if !new_folded.is_empty() {
        writes.add_key(narrow, wording_key(&new_name));
    }
    let mut warnings = Vec::new();
    let settled = settle_pending(
        &graph,
        &mut writes,
        item,
        "forms.split",
        narrow,
        &HashMap::new(),
        Some(value_type.as_str()),
        &mut warnings,
    )?;

    let general = writes.create_entity(
        FIELD,
        &shared,
        None,
        map([
            (
                "definition",
                json!(general_definition
                    .unwrap_or_else(|| format!("Any of: {existing_name}; {new_name}."))),
            ),
            ("value_type", json!(value_type)),
            ("aliases", json!([shared])),
            ("general", json!(true)),
            ("means", json!([field.id.to_string(), narrow.to_string()])),
        ]),
    )?;
    writes.link(general, EdgeRelation::Contains, field.id);
    writes.link(general, EdgeRelation::Contains, narrow);

    decision_note(
        &mut writes,
        &format!(
            "The wording \"{shared}\" names two fields: the items that already meant it now mean \"{existing_name}\", and the item \"{item_label}\" on {form} means \"{new_name}\"."
        ),
        map([
            ("verb", json!("forms.split")),
            ("shared_name", json!(shared)),
            ("existing_name", json!(existing_name)),
            ("new_name", json!(new_name)),
            ("form", json!(form)),
        ]),
        general,
    )?;

    let committed = writes.commit(ctx.runtime, ctx.registry, ctx.token).await?;
    warnings.extend(committed.index_warning);
    Ok(json!({
        "rules_settled": settled,
        "status": "split",
        "general": {"id": general.to_string(), "name": shared},
        "existing": {"id": field.id.to_string(), "name": existing_name},
        "new": {"id": narrow.to_string(), "name": new_name},
        "item": {"id": item.id.to_string(), "label": item_label, "form": form},
        "warnings": warnings,
    }))
}
