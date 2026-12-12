//! The diff of a later version against its base (ADR-222 A37.3): each part of either version
//! marked `unchanged`, `changed`, `added` or `removed` by comparing its two part digests, with the
//! requirements, slots, steps, rules and variants added, removed or changed under it named.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

/// The kinds of element named under a part, in the order a diff entry lists them.
const KINDS: [&str; 5] = ["requirements", "slots", "steps", "rules", "variants"];

/// Each kind's elements under one part, by name, with the content they are compared by.
type Elements = BTreeMap<&'static str, BTreeMap<String, Value>>;

/// The named elements of one part's content, as `contract_parts::project` builds it. Every member
/// of the content is in one element, so a part whose digest moves names at least one.
fn elements(name: &str, content: &Value) -> Elements {
    let mut held = Elements::new();
    let mut put = |kind: &'static str, key: String, value: Value| {
        held.entry(kind).or_default().insert(key, value);
    };
    if let Some(requirement) = name.strip_prefix("requirement:") {
        put(
            "requirements",
            requirement.to_owned(),
            json!({
                "requirement": content["requirement"],
                "facts": content["facts"],
                "conditions": content["conditions"],
            }),
        );
        for slot in content["slots"].as_array().into_iter().flatten() {
            if let Some(slot_name) = slot["name"].as_str() {
                put("slots", slot_name.to_owned(), slot["definition"].clone());
            }
        }
    } else if let Some(slot) = name.strip_prefix("slot:") {
        put("slots", slot.to_owned(), content["slot"].clone());
        for step in content["steps"].as_array().into_iter().flatten() {
            let Some(step_name) = step["name"].as_str() else {
                continue;
            };
            let mut body = step.clone();
            if let Some(object) = body.as_object_mut() {
                object.remove("rules");
                object.remove("variants");
            }
            put("steps", step_name.to_owned(), body);
            // A rule has no name: it is named by its step, its action and the requirement it
            // reads, and numbered in its step's order when two share that name.
            let mut seen: BTreeMap<String, usize> = BTreeMap::new();
            for rule in step["rules"].as_array().into_iter().flatten() {
                let action = match rule["action"].as_str() {
                    Some(action) => action.to_owned(),
                    None => rule["action"].to_string(),
                };
                let mut key = format!("{step_name}/{action}");
                if let Some(requirement) = rule["requirement"].as_str() {
                    key = format!("{key}/{requirement}");
                }
                let count = seen.entry(key.clone()).or_default();
                *count += 1;
                if *count > 1 {
                    key = format!("{key}#{count}");
                }
                put("rules", key, rule.clone());
            }
            // A variant is carried by every step it reaches, the same under each.
            for variant in step["variants"].as_array().into_iter().flatten() {
                if let Some(variant_name) = variant["name"].as_str() {
                    put("variants", variant_name.to_owned(), variant.clone());
                }
            }
        }
    } else if let Some(step) = content["step"].as_str() {
        // The outcome part names its one step.
        put("steps", step.to_owned(), Value::Null);
    }
    held
}

/// Per kind, the names only the proposed side holds, those only the base holds, and those both
/// hold with different content; kinds with none are left out.
fn compare(base: &Elements, proposed: &Elements) -> Map<String, Value> {
    let none = BTreeMap::new();
    let mut under = Map::new();
    for kind in KINDS {
        let before = base.get(kind).unwrap_or(&none);
        let after = proposed.get(kind).unwrap_or(&none);
        let added: Vec<&String> = after
            .keys()
            .filter(|name| !before.contains_key(*name))
            .collect();
        let removed: Vec<&String> = before
            .keys()
            .filter(|name| !after.contains_key(*name))
            .collect();
        let changed: Vec<&String> = after
            .iter()
            .filter(|(name, content)| before.get(*name).is_some_and(|held| held != *content))
            .map(|(name, _)| name)
            .collect();
        let mut entry = Map::new();
        for (member, names) in [("added", added), ("removed", removed), ("changed", changed)] {
            if !names.is_empty() {
                entry.insert(member.to_owned(), json!(names));
            }
        }
        if !entry.is_empty() {
            under.insert(kind.to_owned(), Value::Object(entry));
        }
    }
    under
}

fn index(parts: &[Value]) -> BTreeMap<&str, &Value> {
    parts
        .iter()
        .filter_map(|part| part["part"].as_str().map(|name| (name, part)))
        .collect()
}

/// Each part of the base or the proposed version, by name, as `contract_parts::project` gives
/// them: its change, its base digest where the base has it, its digest where the proposed version
/// has it, and, unless unchanged, what changed under it.
pub(crate) fn diff(base: &[Value], proposed: &[Value]) -> Vec<Value> {
    let base = index(base);
    let proposed = index(proposed);
    let names: BTreeSet<&str> = base.keys().chain(proposed.keys()).copied().collect();
    names
        .into_iter()
        .map(|name| {
            let before = base.get(name).copied();
            let after = proposed.get(name).copied();
            let change = match (before, after) {
                (Some(held), Some(part)) if held["digest"] == part["digest"] => "unchanged",
                (Some(_), Some(_)) => "changed",
                (None, Some(_)) => "added",
                _ => "removed",
            };
            let mut entry = json!({ "part": name, "change": change });
            if let Some(held) = before {
                entry["base_digest"] = held["digest"].clone();
            }
            if let Some(part) = after {
                entry["digest"] = part["digest"].clone();
            }
            if change != "unchanged" {
                let read = |part: Option<&Value>| {
                    part.map_or_else(Elements::new, |part| elements(name, &part["content"]))
                };
                for (kind, named) in compare(&read(before), &read(after)) {
                    entry[kind.as_str()] = named;
                }
            }
            entry
        })
        .collect()
}

#[cfg(test)]
#[path = "part_diff_tests.rs"]
mod tests;
