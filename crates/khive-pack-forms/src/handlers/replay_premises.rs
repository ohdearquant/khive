//! Reject lossy or mismatched grouped-rule exports before staging replay writes.

use khive_runtime::RuntimeError;
use std::collections::{HashMap, HashSet};

use super::{params, premises};
use crate::store::invalid;
use crate::text::normalize;
use crate::vocab::{FIELD, FIELD_VALUE, FORM, FORM_RULE, FORM_SUBJECT};

pub(super) fn check(doc: &params::Args) -> Result<(), RuntimeError> {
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
    for node in nodes {
        let node = params::entry(node, "node")?;
        let Some(properties) = params::object(node, "properties")? else {
            continue;
        };
        if params::text(doc, "format")? == "khive.forms/1"
            && params::text(node, "type")? == FORM_RULE
            && properties.contains_key("when")
        {
            return Err(invalid("rule when requires document format khive.forms/2"));
        }
        let Some(groups) = properties.get("premise_groups") else {
            continue;
        };
        if params::text(node, "type")? != FORM_RULE {
            return Err(invalid("premise_groups belongs only to a form rule"));
        }
        if params::text(doc, "format")? != "khive.forms/2" {
            return Err(invalid(
                "grouped or scoped premises require document format khive.forms/2",
            ));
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
        let mut targets = HashSet::new();
        for leaf in groups.iter().flatten() {
            if let Some(subject) = &leaf.subject {
                let mut matches = 0;
                for candidate in nodes {
                    let candidate = params::entry(candidate, "node")?;
                    if params::text(candidate, "type")? != FORM_SUBJECT {
                        continue;
                    }
                    let Some(p) = params::object(candidate, "properties")? else {
                        continue;
                    };
                    if params::opt_text(p, "form_key")?.as_deref() == Some(form_key.as_str())
                        && params::opt_text(p, "subject_id")?
                            .is_some_and(|id| normalize(&id) == *subject)
                    {
                        matches += 1;
                    }
                }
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
            if kind == FIELD_VALUE {
                let has_field = edges.iter().any(|edge| {
                    edge["target"] == *target
                        && edge["relation"] == "contains"
                        && edge["source"]
                            .as_str()
                            .and_then(|key| by_key.get(key))
                            .is_some_and(|parent| {
                                params::text(parent, "type").is_ok_and(|kind| kind == FIELD)
                            })
                });
                if !has_field {
                    return Err(invalid("a grouped value premise has no containing field"));
                }
            }
            targets.insert(target.clone());
        }
        let mut edge_targets = HashSet::new();
        for edge in edges {
            let edge = params::entry(edge, "edge")?;
            if params::text(edge, "source")? == rule_key
                && params::text(edge, "relation")? == "depends_on"
            {
                let target = params::text(edge, "target")?;
                if !edge_targets.insert(target) {
                    return Err(invalid("a grouped rule repeats a premise edge"));
                }
            }
        }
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
