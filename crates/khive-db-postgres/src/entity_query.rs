//! [`EntityFilter`] as SQL over the entities table under the alias `e`, with the meaning the
//! SQLite backend gives each field.
//!
//! Case folding is ASCII only on both sides, as SQLite's `LOWER` and `LIKE` fold: the name
//! columns are `COLLATE "C"`, under which `lower` changes ASCII letters alone, and the
//! caller's values are folded with `to_ascii_lowercase` before they are bound. JSON predicates
//! read `properties` as `jsonb`; the store's writers only write valid JSON, and a row whose
//! properties text does not parse fails the read instead of being skipped.

use khive_storage::entity::EntityTombstones;
use khive_storage::{
    EntityFilter, PageRequest, SqlValue, StorageCapability, StorageError, StorageResult,
};

use crate::params::Params;

const CAPABILITY: StorageCapability = StorageCapability::Entities;

/// The JSON of `properties`, for the property predicates.
const PROPERTIES: &str = "(e.properties::jsonb)";

pub(crate) fn invalid(operation: &'static str, message: String) -> StorageError {
    StorageError::InvalidInput {
        capability: CAPABILITY,
        operation: operation.into(),
        message,
    }
}

/// The keys of a `$.field[.subfield]` path whose segments are nonempty ASCII alphanumerics or
/// underscores, the only paths the SQLite backend accepts.
pub(crate) fn json_path_keys(path: &str) -> Option<Vec<String>> {
    let keys: Vec<String> = path
        .strip_prefix("$.")?
        .split('.')
        .map(str::to_owned)
        .collect();
    keys.iter()
        .all(|key| !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then_some(keys)
}

/// Refuse a property path the SQLite backend refuses, before any statement runs.
pub(crate) fn validate_paths(filter: &EntityFilter, operation: &'static str) -> StorageResult<()> {
    if let Some((path, _)) = filter
        .property_equalities
        .iter()
        .find(|(path, _)| json_path_keys(path).is_none())
    {
        return Err(invalid(
            operation,
            format!("invalid JSON equality path: {path:?}"),
        ));
    }
    if let Some((path, _)) = filter
        .property_prefixes
        .iter()
        .find(|(path, _)| json_path_keys(path).is_none())
    {
        return Err(invalid(
            operation,
            format!("invalid JSON prefix path: {path:?}"),
        ));
    }
    Ok(())
}

/// The offset as Postgres takes it.
pub(crate) fn offset(page: &PageRequest, operation: &'static str) -> StorageResult<i64> {
    i64::try_from(page.offset).map_err(|_| {
        invalid(
            operation,
            format!(
                "PageRequest: offset must be <= i64::MAX, got {}",
                page.offset
            ),
        )
    })
}

/// `input` matched literally under `LIKE ... ESCAPE '\'`.
fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The value at `path` inside `json`.
///
/// SQLite reads every segment as an object key, and `#>` reads an all-digit segment as an array
/// index when the value it steps into is an array. So each all-digit step is taken only from an
/// object; from anything else the path is missing, as in SQLite.
fn value_at(json: &str, path: &str, params: &mut Params) -> String {
    let keys = json_path_keys(path).unwrap_or_default();
    let guards: Vec<String> = keys
        .iter()
        .enumerate()
        .filter(|(_, key)| key.bytes().all(|byte| byte.is_ascii_digit()))
        .map(|(at, _)| {
            let parent = params.texts(keys[..at].to_vec());
            format!("jsonb_typeof({json} #> {parent}) = 'object'")
        })
        .collect();
    let value = format!("{json} #> {}", params.texts(keys));
    if guards.is_empty() {
        format!("({value})")
    } else {
        format!("(CASE WHEN {} THEN {value} END)", guards.join(" AND "))
    }
}

/// SQLite's `json_extract(json, path) = value`: a JSON number or boolean equals a number
/// (booleans as 0 and 1), a JSON string equals text, an object or array equals text that
/// parses to the same JSON, and SQL NULL or a blob equals nothing.
pub(crate) fn json_equality(
    json: &str,
    path: &str,
    value: &SqlValue,
    params: &mut Params,
) -> String {
    match value {
        SqlValue::Null | SqlValue::Blob(_) => "FALSE".to_owned(),
        SqlValue::Bool(value) => json_equals_integer(json, path, i64::from(*value), params),
        SqlValue::Integer(value) => json_equals_integer(json, path, *value, params),
        SqlValue::Timestamp(value) => {
            json_equals_integer(json, path, value.timestamp_micros(), params)
        }
        SqlValue::Float(value) => {
            let at = value_at(json, path, params);
            let value = params.float(*value);
            format!(
                "(CASE jsonb_typeof({at}) WHEN 'number' THEN ({at})::float8 = {value} \
                 WHEN 'boolean' THEN (CASE WHEN {at} = 'true'::jsonb THEN 1 ELSE 0 END)::float8 = {value} \
                 ELSE FALSE END)"
            )
        }
        SqlValue::Text(value) => json_equals_text(json, path, value, params),
        SqlValue::Json(value) => json_equals_text(json, path, &value.to_string(), params),
        SqlValue::Uuid(value) => json_equals_text(json, path, &value.to_string(), params),
    }
}

fn json_equals_integer(json: &str, path: &str, value: i64, params: &mut Params) -> String {
    let at = value_at(json, path, params);
    let value = params.int(value);
    format!(
        "(CASE jsonb_typeof({at}) WHEN 'number' THEN ({at})::numeric = {value} \
         WHEN 'boolean' THEN (CASE WHEN {at} = 'true'::jsonb THEN 1 ELSE 0 END) = {value} \
         ELSE FALSE END)"
    )
}

fn json_equals_text(json: &str, path: &str, value: &str, params: &mut Params) -> String {
    let at = value_at(json, path, params);
    let text = params.text(value);
    let mut arms = format!("WHEN 'string' THEN ({at} #>> '{{}}') = {text}");
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(value) {
        let kind = match parsed {
            serde_json::Value::Object(_) => Some("object"),
            serde_json::Value::Array(_) => Some("array"),
            _ => None,
        };
        if let Some(kind) = kind {
            let parsed = params.text(parsed.to_string());
            arms.push_str(&format!(" WHEN '{kind}' THEN {at} = ({parsed})::jsonb"));
        }
    }
    format!("(CASE jsonb_typeof({at}) {arms} ELSE FALSE END)")
}

/// SQLite's prefix match: the JSON text at `path` starts with `prefix`; any other value, or a
/// missing one, never matches.
pub(crate) fn json_prefix(json: &str, path: &str, prefix: &str, params: &mut Params) -> String {
    let at = value_at(json, path, params);
    let prefix = params.text(prefix);
    format!("(jsonb_typeof({at}) = 'string' AND starts_with({at} #>> '{{}}', {prefix}))")
}

/// Membership of the entity's type in `types`, falling back to a string `properties.type`
/// when the entity has no type and `legacy_fallback` asks for it.
fn type_predicate(types: &str, legacy_fallback: bool) -> String {
    if legacy_fallback {
        format!(
            "(CASE WHEN e.entity_type IS NOT NULL THEN e.entity_type = ANY({types}) \
             WHEN jsonb_typeof({PROPERTIES} -> 'type') = 'string' \
             THEN ({PROPERTIES} ->> 'type') = ANY({types}) ELSE FALSE END)"
        )
    } else {
        format!("e.entity_type = ANY({types})")
    }
}

/// The WHERE clause, with its leading space, that selects the entities `filter` names in
/// `namespace`, or in `filter.namespaces` when it lists any.
pub(crate) fn entity_where(
    entities: &str,
    aliases: &str,
    namespace: &str,
    filter: &EntityFilter,
    params: &mut Params,
) -> String {
    let namespaces = if filter.namespaces.is_empty() {
        vec![namespace.to_owned()]
    } else {
        filter.namespaces.clone()
    };
    let namespaces = params.texts(namespaces);
    let mut conditions = vec![format!("e.namespace = ANY({namespaces})")];
    match filter.tombstones {
        EntityTombstones::Live => conditions.push("e.deleted_at IS NULL".to_owned()),
        EntityTombstones::All => {}
        EntityTombstones::Only => conditions.push("e.deleted_at IS NOT NULL".to_owned()),
    }
    if !filter.ids.is_empty() {
        let ids = params.texts(filter.ids.iter().map(ToString::to_string).collect());
        conditions.push(format!("e.id = ANY({ids})"));
    }
    if !filter.kinds.is_empty() {
        let kinds = params.texts(filter.kinds.clone());
        conditions.push(format!("e.kind = ANY({kinds})"));
    }
    let fallback = filter.legacy_entity_type_fallback;
    if !filter.entity_types.is_empty() {
        let types = params.texts(filter.entity_types.clone());
        conditions.push(type_predicate(&types, fallback));
    }
    if !filter.entity_types_by_kind.is_empty() {
        let mut groups = Vec::new();
        for (kind, types) in &filter.entity_types_by_kind {
            if types.is_empty() {
                continue;
            }
            let kind = params.text(kind.clone());
            let types = params.texts(types.clone());
            groups.push(format!(
                "(e.kind = {kind} AND {})",
                type_predicate(&types, fallback)
            ));
        }
        conditions.push(if groups.is_empty() {
            "FALSE".to_owned()
        } else {
            format!("({})", groups.join(" OR "))
        });
    }
    if let Some(prefix) = &filter.name_prefix {
        let pattern = params.text(format!("{}%", escape_like(prefix)).to_ascii_lowercase());
        conditions.push(format!("lower(e.name) LIKE {pattern} ESCAPE '\\'"));
    }
    if let Some(exact) = &filter.name_exact {
        let exact = params.text(exact.clone());
        conditions.push(format!("e.name = {exact}"));
    }
    if let Some(exact) = &filter.name_or_alias_exact {
        let exact = params.text(exact.clone());
        conditions.push(format!(
            "e.id IN (SELECT named.id FROM {entities} named \
             WHERE named.namespace = ANY({namespaces}) AND named.name = {exact} \
             UNION ALL SELECT held.entity_id FROM {aliases} held \
             WHERE held.namespace = ANY({namespaces}) AND held.alias = {exact})",
        ));
    }
    if !filter.names_ci.is_empty() {
        let names = params.texts(
            filter
                .names_ci
                .iter()
                .map(|name| name.to_ascii_lowercase())
                .collect(),
        );
        conditions.push(format!("lower(e.name) = ANY({names})"));
    }
    if !filter.tags_any.is_empty() {
        // The caller's tags fold fully and the stored ones by ASCII, as on SQLite.
        let tags = params.texts(
            filter
                .tags_any
                .iter()
                .map(|tag| tag.to_lowercase())
                .collect(),
        );
        conditions.push(format!(
            "EXISTS (SELECT 1 FROM jsonb_array_elements_text(e.tags::jsonb) AS tag(value) \
             WHERE lower(tag.value COLLATE \"C\") = ANY({tags}))"
        ));
    }
    for (path, value) in &filter.property_equalities {
        conditions.push(json_equality(PROPERTIES, path, value, params));
    }
    for (path, prefix) in &filter.property_prefixes {
        conditions.push(json_prefix(PROPERTIES, path, prefix, params));
    }
    format!(" WHERE {}", conditions.join(" AND "))
}

/// A page that asks for exactly the listed ids and nothing else, whose total is its length.
pub(crate) fn is_complete_id_lookup(filter: &EntityFilter, page: &PageRequest) -> bool {
    !filter.ids.is_empty()
        && filter.property_equalities.is_empty()
        && filter.property_prefixes.is_empty()
        && filter.kinds.is_empty()
        && filter.entity_types.is_empty()
        && filter.entity_types_by_kind.is_empty()
        && filter.name_prefix.is_none()
        && filter.name_exact.is_none()
        && filter.name_or_alias_exact.is_none()
        && filter.tags_any.is_empty()
        && filter.names_ci.is_empty()
        && page.offset == 0
        && usize::try_from(page.limit).ok() == Some(filter.ids.len())
}

#[cfg(test)]
#[path = "entity_query_tests.rs"]
mod tests;
