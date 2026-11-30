//! Discovery from native handler declarations and optional mounted providers.

use khive_runtime::{RuntimeError, VerbRegistry};
use khive_types::HandlerDef;
use serde_json::Value;

/// Render a `HandlerDef`'s params as a one-line call shape a caller can copy
/// and fill in, e.g. `search(kind, query, limit?, entity_kind?, ...)`.
///
/// Required params are listed bare; optional params carry a trailing `?`.
/// This is deliberately compact (names only, no types/descriptions) — the
/// full schema is still available per-verb via `help=true`; `verbs()` is a
/// catalog, not a `help=true` dump for every row.
fn compact_signature(handler: &HandlerDef) -> String {
    let params = handler
        .params
        .iter()
        .map(|p| {
            if p.required {
                p.name.to_string()
            } else {
                format!("{}?", p.name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{}({params})", handler.name)
}

#[derive(serde::Deserialize)]
struct VerbsParams {
    category: Option<String>,
    pack: Option<String>,
}

fn verbs_params(params: Value) -> Result<VerbsParams, RuntimeError> {
    serde_json::from_value(params).map_err(|error| RuntimeError::InvalidInput(error.to_string()))
}

fn native_rows(registry: &VerbRegistry, include: impl Fn(&str) -> bool) -> Vec<Value> {
    registry.all_verbs_with_names().into_iter()
        .filter(|(_, handler)| include(handler.name))
        .map(|(pack, handler)| serde_json::json!({
            "verb": handler.name, "pack": pack, "description": handler.description,
            "category": format!("{:?}", handler.category), "signature": compact_signature(handler),
        }))
        .collect()
}

fn catalog_result(params: VerbsParams, mut verbs: Vec<Value>, packs: Option<Vec<&str>>) -> Value {
    // Ordinary discovery counts registered packs, including empty ones.
    // Restricted discovery derives its keys from the retained native rows.
    let mut counts: std::collections::BTreeMap<&str, usize> = match packs {
        Some(packs) => packs.into_iter().map(|pack| (pack, 0)).collect(),
        None => verbs
            .iter()
            .filter_map(|row| row["pack"].as_str())
            .map(|pack| (pack, 0))
            .collect(),
    };
    for row in &verbs {
        if let Some(count) = row["pack"].as_str().and_then(|pack| counts.get_mut(pack)) {
            *count += 1;
        }
    }
    let pack_counts = serde_json::json!(counts);
    verbs.retain(|verb| {
        params.category.as_deref().is_none_or(|filter| {
            verb["category"]
                .as_str()
                .is_some_and(|value| value.eq_ignore_ascii_case(filter))
        }) && params.pack.as_deref().is_none_or(|filter| {
            verb["pack"]
                .as_str()
                .is_some_and(|value| value.eq_ignore_ascii_case(filter))
        })
    });
    serde_json::json!({"total": verbs.len(), "verbs": verbs, "pack_counts": pack_counts})
}

/// Build the ordinary `verbs` response from selected native declarations without reading mounted providers.
/// Used by the restricted stdio bridge for standalone discovery (ADR-049 Amendment 17).
pub fn native_verb_catalog(
    registry: &VerbRegistry,
    params: Value,
    include: impl Fn(&str) -> bool,
) -> Result<Value, RuntimeError> {
    Ok(catalog_result(
        verbs_params(params)?,
        native_rows(registry, include),
        None,
    ))
}

/// Handle ordinary discovery over every registered native and mounted provider.
pub(crate) async fn handle_verbs(
    params: Value,
    registry: &VerbRegistry,
) -> Result<Value, RuntimeError> {
    let params = verbs_params(params)?;
    let mut verbs = native_rows(registry, |_| true);
    verbs.extend(registry.mounted_verb_catalog().await?);
    Ok(catalog_result(params, verbs, Some(registry.pack_names())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ordinary_pack_counts_keep_only_registered_keys() {
        let verbs = vec![
            json!({"verb": "stats", "pack": "kg"}),
            json!({"verb": "provider.read", "pack": "unregistered"}),
        ];
        let result = catalog_result(
            verbs_params(json!({})).unwrap(),
            verbs.clone(),
            Some(vec!["kg", "empty"]),
        );

        assert_eq!(result["pack_counts"], json!({"kg": 1, "empty": 0}));
        assert_eq!(result["total"], 2);
        assert_eq!(result["verbs"], json!(verbs));
    }
}
