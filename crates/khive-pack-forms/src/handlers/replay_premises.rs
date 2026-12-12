//! Reject lossy or mismatched grouped-rule exports before staging replay writes.

use khive_runtime::RuntimeError;
use serde_json::Value;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

use super::{document_format, params, premises};
use crate::store::invalid;
use crate::text::normalize;
use crate::vocab::{FIELD, FIELD_VALUE, FORM, FORM_RULE, FORM_SUBJECT, FORM_TERM};

pub(super) fn check(doc: &params::Args) -> Result<(), RuntimeError> {
    let format = params::text(doc, "format")?;
    let nodes = params::list(doc, "nodes")?;
    let edges = params::list(doc, "edges")?;
    let mut by_key = HashMap::new();
    for node in nodes {
        let node = params::entry(node, "node")?;
        let key = params::text(node, "key")?;
        if by_key.insert(key.clone(), node).is_some() {
            return Err(invalid(format!("the document lists node {key} twice")));
        }
    }
    let index = OnceCell::new();
    let channels = channel_terms(nodes);
    for node in nodes {
        document_format::check_node(&format, node)?;
        let node = params::entry(node, "node")?;
        let Some(properties) = params::object(node, "properties")? else {
            continue;
        };
        let Some(groups) = properties.get("premise_groups") else {
            continue;
        };
        if params::text(node, "type")? != FORM_RULE {
            return Err(invalid("premise_groups belongs only to a form rule"));
        }
        let groups = premises::parse(groups)?;
        let rule_key = params::text(node, "key")?;
        let form_key = params::text(properties, "form_key")?;
        let owner = by_key
            .get(&form_key)
            .ok_or_else(|| invalid("a grouped rule's owning form is missing"))?;
        if params::text(owner, "type")? != FORM {
            return Err(invalid("a grouped rule's owner must be a form"));
        }
        // Building an index never emits a refusal ahead of the legacy checks. A
        // malformed structure takes the old ordered scans for this document.
        let index = index.get_or_init(|| DocumentIndex::build(nodes, edges, &by_key).ok());
        let mut targets = HashSet::new();
        for leaf in groups.iter().flatten() {
            if let Some(channel) = &leaf.channel {
                if !channels.contains(&normalize(channel)) {
                    return Err(invalid(format!(
                        "grouped premise channel {channel:?} names no channel term of the document by the term's own name"
                    )));
                }
                continue;
            }
            if let Some(subject) = &leaf.subject {
                let matches = match index {
                    Some(index) => index
                        .subjects
                        .get(&form_key)
                        .and_then(|subjects| subjects.get(subject))
                        .copied()
                        .unwrap_or(0),
                    None => subject_count(nodes, &form_key, subject)?,
                };
                if matches != 1 {
                    return Err(invalid(format!("grouped premise subject {subject:?} is not uniquely declared by its owning form revision")));
                }
            }
            let Some(target) = &leaf.target else {
                continue;
            };
            let target_node = by_key
                .get(target)
                .ok_or_else(|| invalid(format!("grouped premise target {target:?} is missing")))?;
            let kind = params::text(target_node, "type")?;
            if kind != FIELD && kind != FIELD_VALUE {
                return Err(invalid(
                    "a grouped premise target must be a field or field value",
                ));
            }
            // A compared yes/no answer belongs to a boolean field alone (ADR-223 A14.4).
            if leaf.answer.is_some()
                && (kind != FIELD
                    || params::object(target_node, "properties")?
                        .and_then(|properties| properties.get("value_type"))
                        .and_then(Value::as_str)
                        != Some("boolean"))
            {
                return Err(invalid(
                    "a grouped premise that compares a true or false answer must target a boolean field",
                ));
            }
            if kind == FIELD_VALUE {
                let has_field = match index {
                    Some(index) => index.contained_values.contains(target),
                    None => edges.iter().any(|edge| {
                        #[cfg(test)]
                        tests::visit_edge();
                        containing_field_target(edge, &by_key) == Some(target.as_str())
                    }),
                };
                if !has_field {
                    return Err(invalid("a grouped value premise has no containing field"));
                }
            }
            targets.insert(target.clone());
        }
        let edge_targets = match index {
            Some(index) => {
                let mut targets = HashSet::new();
                for target in index.dependencies.get(&rule_key).into_iter().flatten() {
                    if !targets.insert(target.clone()) {
                        return Err(invalid("a grouped rule repeats a premise edge"));
                    }
                }
                targets
            }
            None => dependency_targets(edges, &rule_key)?,
        };
        if targets != edge_targets {
            return Err(invalid(
                "a grouped rule's bound targets disagree with its premise edges",
            ));
        }
        if let Some(summary) = properties.get("premises_pending") {
            if *summary != serde_json::json!(premises::pending_summary(&groups)) {
                return Err(invalid(
                    "a grouped rule's pending summary disagrees with its groups",
                ));
            }
        }
    }
    Ok(())
}

/// The own names of the document's channel terms, folded (ADR-223 A13.7). A
/// load stores a channel leaf under its term's own name and a check compares
/// the leaf with that name, so a leaf naming an alias would never hold.
fn channel_terms(nodes: &[Value]) -> HashSet<String> {
    nodes
        .iter()
        .filter(|node| {
            node.get("type").and_then(Value::as_str) == Some(FORM_TERM)
                && node["properties"]["list"] == "channel"
        })
        .filter_map(|node| node.get("name").and_then(Value::as_str))
        .map(normalize)
        .collect()
}

/// One optional, replay-local index. It preserves raw containment comparisons
/// separately from the text-normalized subject and dependency lookups.
struct DocumentIndex {
    subjects: HashMap<String, HashMap<String, usize>>,
    contained_values: HashSet<String>,
    dependencies: HashMap<String, Vec<String>>,
}

impl DocumentIndex {
    fn build(
        nodes: &[Value],
        edges: &[Value],
        by_key: &HashMap<String, &params::Args>,
    ) -> Result<Self, RuntimeError> {
        let mut index = Self {
            subjects: HashMap::new(),
            contained_values: HashSet::new(),
            dependencies: HashMap::new(),
        };
        for candidate in nodes {
            #[cfg(test)]
            tests::visit_node();
            let candidate = params::entry(candidate, "node")?;
            if params::text(candidate, "type")? != FORM_SUBJECT {
                continue;
            }
            let Some(p) = params::object(candidate, "properties")? else {
                continue;
            };
            let owner = params::opt_text(p, "form_key")?;
            let subject = params::opt_text(p, "subject_id")?;
            if let (Some(owner), Some(subject)) = (owner, subject) {
                *index
                    .subjects
                    .entry(owner)
                    .or_default()
                    .entry(normalize(&subject))
                    .or_default() += 1;
            }
        }
        for edge in edges {
            #[cfg(test)]
            tests::visit_edge();
            if let Some(target) = containing_field_target(edge, by_key) {
                index.contained_values.insert(target.to_owned());
            }
            let edge = params::entry(edge, "edge")?;
            let source = params::text(edge, "source")?;
            if params::text(edge, "relation")? == "depends_on" {
                index
                    .dependencies
                    .entry(source)
                    .or_default()
                    .push(params::text(edge, "target")?);
            }
        }
        Ok(index)
    }
}

fn containing_field_target<'a>(
    edge: &'a Value,
    by_key: &HashMap<String, &params::Args>,
) -> Option<&'a str> {
    if edge["relation"] == "contains"
        && edge["source"]
            .as_str()
            .and_then(|key| by_key.get(key))
            .is_some_and(|parent| params::text(parent, "type").is_ok_and(|kind| kind == FIELD))
    {
        edge["target"].as_str()
    } else {
        None
    }
}

fn subject_count(nodes: &[Value], form_key: &str, subject: &str) -> Result<usize, RuntimeError> {
    let mut matches = 0;
    for candidate in nodes {
        #[cfg(test)]
        tests::visit_node();
        let candidate = params::entry(candidate, "node")?;
        if params::text(candidate, "type")? != FORM_SUBJECT {
            continue;
        }
        let Some(p) = params::object(candidate, "properties")? else {
            continue;
        };
        if params::opt_text(p, "form_key")?.as_deref() == Some(form_key)
            && params::opt_text(p, "subject_id")?.is_some_and(|id| normalize(&id) == subject)
        {
            matches += 1;
        }
    }
    Ok(matches)
}

fn dependency_targets(edges: &[Value], rule_key: &str) -> Result<HashSet<String>, RuntimeError> {
    let mut targets = HashSet::new();
    for edge in edges {
        #[cfg(test)]
        tests::visit_edge();
        let edge = params::entry(edge, "edge")?;
        if params::text(edge, "source")? == rule_key
            && params::text(edge, "relation")? == "depends_on"
        {
            let target = params::text(edge, "target")?;
            if !targets.insert(target) {
                return Err(invalid("a grouped rule repeats a premise edge"));
            }
        }
    }
    Ok(targets)
}

#[cfg(test)]
mod tests;
