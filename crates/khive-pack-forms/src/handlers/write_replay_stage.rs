//! The staging of forms.replay: every row a replay of a document writes, checked as replay
//! checks it before anything is written.

use std::collections::{HashMap, HashSet};

use khive_runtime::{NamespaceToken, RuntimeError};
use khive_types::EdgeRelation;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::super::params::{self, Args};
use super::replay_units::{ReplayIds, Row, RowKind, Staged};
use super::{check_replay_pending, proposed, relation_named, DECISION, LOG_KEYS};
use crate::store::{
    document_type_entity_key, field_name_key, form_revision_entity_key, invalid, issuer_entity_key,
    known_as_pairs, node_content_key, property_map, scalar, staged_property_text, strings,
    wording_key, Graph, Writes,
};
use crate::text::normalize;
use crate::vocab::{
    self, DOCUMENT_TYPE, FIELD, FIELD_VALUE, FORM, FORM_ISSUER, FORM_ITEM, FORM_TERM,
};

fn check_replay_key(
    name: &str,
    supplied: &str,
    computed: Option<String>,
) -> Result<(), RuntimeError> {
    match computed {
        Some(key) if key == supplied => Ok(()),
        Some(key) => Err(invalid(format!(
            "replay_key_mismatch: node {name:?} has supplied key {supplied:?}, recomputed key {key:?}"
        ))),
        None => Err(invalid(format!(
            "replay_key_mismatch: node {name:?} has supplied key {supplied:?}, but its content key cannot be computed"
        ))),
    }
}

/// Stage every row of a replay of `doc` into the namespace `graph` holds, with the ids `scheme`
/// gives them, refusing as replay refuses before it writes anything. A node `graph` holds under
/// the id `scheme` gives it is the replay's own, written by an earlier unit, and no clash.
pub(super) fn stage_replay(
    token: &NamespaceToken,
    doc: &Args,
    graph: &Graph,
    scheme: &ReplayIds,
) -> Result<Staged, RuntimeError> {
    let nodes = params::list(doc, "nodes")?;
    let edges = params::list(doc, "edges")?;
    let log = params::list(doc, "log")?;

    let present: HashMap<String, Uuid> = graph
        .nodes()
        .filter_map(|n| graph.key(n.id).map(|key| (key, n.id)))
        .collect();

    let mut ids: HashMap<String, Uuid> = HashMap::new();
    let mut clashes = Vec::new();
    for node in nodes {
        let key = params::text(params::entry(node, "node")?, "key")?;
        let id = scheme.node(&key);
        if present.get(&key).is_some_and(|holder| *holder != id) {
            clashes.push(key.clone());
        }
        if ids.insert(key.clone(), id).is_some() {
            return Err(invalid(format!("the document lists node {key} twice")));
        }
    }
    let id_of = |key: &str| -> Result<Uuid, RuntimeError> {
        ids.get(key).copied().ok_or_else(|| {
            invalid(format!(
                "the document refers to {key}, which it does not list"
            ))
        })
    };

    // The role terms the document carries, by folded name: a role issuer declaration must
    // name one of them, as forms.terms reads it, or nothing is written.
    let mut role_terms: HashSet<String> = HashSet::new();
    for node in nodes {
        let node = params::entry(node, "node")?;
        let is_role = node.get("type").and_then(Value::as_str) == Some(FORM_TERM)
            && node
                .get("properties")
                .and_then(|properties| properties.get("list"))
                .and_then(Value::as_str)
                == Some("role");
        if let Some(name) = node.get("name").and_then(Value::as_str).filter(|_| is_role) {
            role_terms.insert(normalize(name));
        }
    }

    let own: HashSet<Uuid> = ids.values().copied().collect();
    let mut rows = Vec::new();
    let mut fields = HashMap::new();
    let mut field_values = Vec::new();
    // The field of the document that answers to each folded wording.
    let mut wording_fields: HashMap<String, String> = HashMap::new();
    for node in nodes {
        let node = params::entry(node, "node")?;
        let mut writes = Writes::new(token);
        let key = node
            .get("key")
            .and_then(scalar)
            .ok_or_else(|| invalid("key is required"))?;
        let entity_type = params::text(node, "type")?;
        if !vocab::ALL_TYPES.contains(&entity_type.as_str()) {
            return Err(invalid(format!(
                "node {key} has type \"{entity_type}\", not a forms type"
            )));
        }
        let id = id_of(key.trim())?;
        let name = params::text(node, "name")?;
        let mut properties = params::object(node, "properties")?
            .cloned()
            .unwrap_or_default();
        proposed::validate_replay(&entity_type, &properties)?;
        if let Some(declarations) = properties.get("role_issuer_classes") {
            if entity_type != FORM {
                return Err(invalid(
                    "role_issuer_classes belongs only to a form revision",
                ));
            }
            for (role, _) in crate::handlers::lines::role_issuer_classes(declarations)? {
                if !role_terms.contains(&normalize(&role)) {
                    return Err(invalid(format!(
                        "role issuer declaration names \"{role}\", which is no role term of the document; nothing was written"
                    )));
                }
            }
        }
        if entity_type == FORM {
            params::validate_printed_identifiers(&properties)?;
            if let Some(pending) = properties.get("relations_pending") {
                check_replay_pending(key.trim(), pending)?;
            }
        }
        if let Some(means) = properties.get("means") {
            let mapped = strings(Some(means))
                .iter()
                .map(|k| id_of(k).map(|id| id.to_string()))
                .collect::<Result<Vec<_>, _>>()?;
            properties.insert("means".to_owned(), json!(mapped));
        }
        if let Some(groups) = properties.get("premise_groups") {
            let mapped = super::super::premises::map_targets(groups, |key| {
                id_of(key).map(|id| id.to_string())
            })?;
            properties.insert("premise_groups".to_owned(), mapped);
        }
        if let Some(sources) = properties.get("computed_from") {
            let mapped = crate::handlers::computed::map_fields(sources, |key| {
                id_of(key).map(|id| id.to_string())
            })?;
            properties.insert("computed_from".to_owned(), mapped);
        }
        // A field's names in vocabularies are keys as well as a property.
        if entity_type == FIELD {
            for (vocabulary, name) in known_as_pairs(properties.get("known_as")) {
                writes.add_key(id, field_name_key(&vocabulary, &name));
            }
        }
        // A field claims its name and each alias, as forms.load claims them, and
        // a general field claims none.
        let general = properties.get("general").and_then(Value::as_bool) == Some(true);
        if entity_type == FIELD && !general {
            let aliases = strings(properties.get("aliases"));
            let mut seen = HashSet::new();
            for wording in std::iter::once(&name).chain(&aliases) {
                let folded = normalize(wording);
                if folded.is_empty() || !seen.insert(folded.clone()) {
                    continue;
                }
                if let Some(other) = wording_fields.insert(folded, name.clone()) {
                    return Err(invalid(format!(
                        "replay_wording_shared: fields \"{other}\" and \"{name}\" of the document both answer to \"{wording}\", nothing was written"
                    )));
                }
                writes.add_key(id, wording_key(wording));
            }
        }
        let properties = property_map(properties)?;
        if entity_type != FIELD_VALUE {
            check_replay_key(
                &name,
                &key,
                node_content_key(
                    &entity_type,
                    &name,
                    |key| properties.get(key).and_then(staged_property_text),
                    || None,
                ),
            )?;
        }
        // A document type and an issuer claim what identifies them, as forms.load claims them.
        let identity_claim = match entity_type.as_str() {
            DOCUMENT_TYPE => properties
                .get("document_type_id")
                .and_then(staged_property_text)
                .map(|type_id| document_type_entity_key(&type_id)),
            FORM_ISSUER => Some(issuer_entity_key(&name)),
            _ => None,
        };
        let description = if entity_type == FORM_ITEM {
            match node.get("description") {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) => Some(text.clone()),
                Some(_) => return Err(invalid("description must be a string")),
            }
        } else {
            params::opt_text(node, "description")?
        };
        writes.create_entity_with_id(id, &entity_type, &name, description.as_deref(), properties);
        if let Some(claim) = identity_claim {
            writes.add_key(id, claim);
        }
        match entity_type.as_str() {
            FORM => writes.add_key(id, form_revision_entity_key(&key)?),
            FIELD => {
                fields.insert(id, name);
            }
            FIELD_VALUE => field_values.push((id, name, key)),
            _ => {}
        }
        rows.push(Row {
            writes,
            ids: vec![(id, RowKind::Node(entity_type))],
        });
    }
    // Export chooses the first containing field by name (UUID only breaks ties).
    let mut parent_fields = HashMap::<Uuid, &str>::new();
    for (index, edge) in edges.iter().enumerate() {
        let edge = params::entry(edge, "edge")?;
        let source = id_of(&params::text(edge, "source")?)?;
        let relation = relation_named(&params::text(edge, "relation")?)?;
        let target = id_of(&params::text(edge, "target")?)?;
        if relation == EdgeRelation::Contains {
            if let Some(name) = fields.get(&source).map(String::as_str) {
                parent_fields
                    .entry(target)
                    .and_modify(|held| *held = (*held).min(name))
                    .or_insert(name);
            }
        }
        let id = scheme.edge(index);
        let mut writes = Writes::new(token);
        writes.link_with_id(id, source, relation, target);
        rows.push(Row {
            writes,
            ids: vec![(id, RowKind::Edge)],
        });
    }
    for (id, name, key) in field_values {
        check_replay_key(
            &name,
            &key,
            node_content_key(
                FIELD_VALUE,
                &name,
                |_| None,
                || parent_fields.get(&id).copied(),
            ),
        )?;
    }
    if !clashes.is_empty() {
        clashes.sort();
        return Err(invalid(format!(
            "{} node(s) of the document are already present, nothing was written: {}",
            clashes.len(),
            clashes
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    // A replayed field claims its wordings, and a field already here may answer
    // to one of them or keep it as a former name.
    if !fields.is_empty() {
        let held = graph
            .of_type(FIELD)
            .iter()
            .filter(|field| !own.contains(&field.id))
            .count();
        if held > 0 {
            return Err(invalid(format!(
                "replay_namespace_holds_fields: the namespace holds {held} field(s); forms.replay writes fields only into a namespace that holds none, nothing was written"
            )));
        }
    }
    for (index, entry) in log.iter().enumerate() {
        let entry = params::entry(entry, "log entry")?;
        let properties: Map<String, Value> = params::object(entry, "properties")?
            .map(|p| {
                p.iter()
                    .filter(|(k, _)| LOG_KEYS.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let note = scheme.log(index);
        let mut writes = Writes::new(token);
        writes.create_note_with_id(note, DECISION, &params::text(entry, "content")?, properties)?;
        let mut row_ids = vec![(note, RowKind::Note)];
        for (link, target) in params::string_list(entry, "annotates")?.iter().enumerate() {
            let id = scheme.log_link(index, link);
            writes.link_with_id(id, note, EdgeRelation::Annotates, id_of(target)?);
            row_ids.push((id, RowKind::Edge));
        }
        rows.push(Row {
            writes,
            ids: row_ids,
        });
    }

    Ok(Staged {
        rows,
        counts: json!({"nodes": nodes.len(), "edges": edges.len(), "log": log.len()}),
    })
}
