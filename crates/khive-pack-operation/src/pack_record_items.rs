//! Parsing and pre-unit checks for the items of one `operation.record` call.

use serde_json::{Map, Value};

use khive_runtime::RuntimeError;

use crate::definition::{canonical_json, declared_subjects, digest, fold, Refusal};
use crate::frontier::{Payload, Placed};

use super::{parse_identity, parse_time, Loaded, Params};

/// The algorithms a document record's digest may name (ADR-222 A8.2), each with the number of hex
/// digits of its full output.
const DOCUMENT_DIGEST_ALGORITHMS: &[(&str, usize)] = &[
    ("sha256", 64),
    ("sha384", 96),
    ("sha512", 128),
    ("blake3", 64),
];

/// Whether `value` is `<algorithm>:<hex>`, the algorithm one of `DOCUMENT_DIGEST_ALGORITHMS` and the
/// hex that algorithm's full output, both in lowercase. A record imported from a records document
/// is not read through here, so a value held before the check keeps its form.
fn is_document_digest(value: &str) -> bool {
    let Some((algorithm, hex)) = value.split_once(':') else {
        return false;
    };
    DOCUMENT_DIGEST_ALGORITHMS
        .iter()
        .any(|(name, digits)| *name == algorithm && hex.len() == *digits)
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) struct Prepared {
    pub(super) key: String,
    pub(super) payload: Payload,
    pub(super) digest: String,
    pub(super) bytes: Vec<u8>,
    pub(super) observed_at_us: Option<i64>,
    /// The change the record belongs to (ADR-222 A15.3), kept in its payload bytes.
    pub(super) change: Option<String>,
}

const ITEM_FIELDS_BINDING: &[&str] = &[
    "kind",
    "key",
    "observed_at",
    "slot",
    "identity",
    "role",
    "qualifier",
];
const ITEM_FIELDS_FACT: &[&str] = &["kind", "key", "observed_at", "field", "value", "identity"];
const ITEM_FIELDS_ACT: &[&str] = &[
    "kind",
    "key",
    "observed_at",
    "step",
    "identity",
    "act_type",
    "by",
    "role",
    "document",
    "document_type",
];
const ITEM_FIELDS_VARIANT: &[&str] = &["kind", "key", "observed_at", "variant"];
const ITEM_FIELDS_OBSERVATION: &[&str] = &[
    "kind",
    "key",
    "observed_at",
    "word",
    "producer",
    "identity",
    "by",
    "check",
    "text",
    "about",
];
const ITEM_FIELDS_DOCUMENT: &[&str] = &[
    "kind",
    "key",
    "observed_at",
    "document_type",
    "reference",
    "digest",
    "issued_by",
    "issued_on",
    "form",
    "revision",
];
const ITEM_FIELDS_GOAL: &[&str] = &["kind", "key", "observed_at", "goal"];
const ITEM_FIELDS_TYPING: &[&str] = &[
    "kind",
    "key",
    "observed_at",
    "type",
    "version",
    "type_namespace",
];

/// Encode an item: its payload bytes and the digest a retry of the same item matches. A
/// `change` key is written into the payload's bytes beside its fields, and left out when
/// absent, so the bytes of an item without one do not move (ADR-222 A15.3).
pub(super) fn prepare(
    params: &Params,
    payload: Payload,
    key: String,
    observed_at_us: Option<i64>,
    change: Option<String>,
) -> Result<Prepared, RuntimeError> {
    let encode_error = |error| params.invalid(format!("could not encode record: {error}"));
    let mut payload_value = serde_json::to_value(&payload).map_err(encode_error)?;
    if let (Some(change), Value::Object(fields)) = (&change, &mut payload_value) {
        fields.insert("change".to_owned(), Value::String(change.clone()));
    }
    let bytes = canonical_json(&payload_value)
        .map_err(encode_error)?
        .into_bytes();
    let envelope = Value::Object(Map::from_iter([
        ("payload".to_owned(), payload_value),
        (
            "observed_at_us".to_owned(),
            observed_at_us.map_or(Value::Null, Value::from),
        ),
    ]));
    let digest = digest(canonical_json(&envelope).map_err(encode_error)?.as_bytes());
    Ok(Prepared {
        key,
        payload,
        digest,
        bytes,
        observed_at_us,
        change,
    })
}

/// Items one `operation.record` call takes. Every item is parsed and checked against the pinned
/// type before the write unit opens, so this bounds the work and the unit of one call.
pub(crate) const MAX_RECORD_ITEMS: usize = 1000;

/// Bytes a fact's value may hold, measured as its compact JSON. A fact is stored whole and read
/// back by every frontier of its operation.
pub(crate) const MAX_FACT_VALUE_BYTES: usize = 8192;

/// Record keys one observation's `about` names. Each is looked up inside the write unit, so
/// this bounds the reads one item makes there.
pub(crate) const MAX_ABOUT_KEYS: usize = 64;

/// Bytes one record key named in `about` may hold.
pub(crate) const MAX_ABOUT_KEY_BYTES: usize = 512;

pub(super) fn parse_item(
    params: &Params,
    index: usize,
    value: &Value,
) -> Result<Prepared, RuntimeError> {
    let Some(object) = value.as_object() else {
        return Err(params.invalid(format!("items[{index}] must be an object")));
    };
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| params.invalid(format!("items[{index}].kind must be a string")))?;
    let allowed = match kind {
        "binding" => ITEM_FIELDS_BINDING,
        "fact" => ITEM_FIELDS_FACT,
        "act" => ITEM_FIELDS_ACT,
        "variant" => ITEM_FIELDS_VARIANT,
        "observation" => ITEM_FIELDS_OBSERVATION,
        "document" => ITEM_FIELDS_DOCUMENT,
        "goal" => ITEM_FIELDS_GOAL,
        "typing" => ITEM_FIELDS_TYPING,
        other => {
            return Err(params.invalid(format!(
                "items[{index}].kind must be binding, fact, act, observation, document, variant, goal or typing, got {other:?}"
            )))
        }
    };
    // Every kind takes the `change` key of its call (A15.3).
    if let Some(name) = object
        .keys()
        .find(|name| *name != "change" && !allowed.contains(&name.as_str()))
    {
        return Err(params.invalid(format!("items[{index}]: {kind} takes no field {name:?}")));
    }
    let key = match object.get("key") {
        Some(Value::String(key)) if !key.trim().is_empty() => key.clone(),
        _ => return Err(params.invalid(format!("items[{index}].key must be a non-empty string"))),
    };
    let observed_at_us = match object.get("observed_at") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(
            parse_time(raw)
                .map_err(|m| params.invalid(format!("items[{index}].observed_at: {m}")))?,
        ),
        Some(_) => {
            return Err(params.invalid(format!("items[{index}].observed_at must be a string")))
        }
    };
    let identity = match object.get("identity") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_identity(params, &format!("items[{index}]"), value)?),
    };
    let name = |field: &str| -> Result<String, RuntimeError> {
        match object.get(field) {
            Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.clone()),
            _ => Err(params.invalid(format!("items[{index}].{field} must be a non-empty string"))),
        }
    };
    let optional_name = |field: &str| -> Result<Option<String>, RuntimeError> {
        match object.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(_) => name(field).map(Some),
        }
    };
    let change = optional_name("change")?;
    let payload = match kind {
        "variant" => Payload::Variant {
            variant: name("variant")?,
        },
        "binding" => Payload::Binding {
            slot: name("slot")?,
            identity: identity.ok_or_else(|| {
                params.invalid(format!("items[{index}]: a binding needs an identity"))
            })?,
            role: optional_name("role")?,
            qualifier: optional_name("qualifier")?,
        },
        "goal" => Payload::Goal {
            goal: name("goal")?,
        },
        // The namespace and digest are resolved in `record`, against the published version and
        // its approvals, before the item is prepared again (A15.9).
        "typing" => Payload::Typing {
            namespace: optional_name("type_namespace")?.unwrap_or_default(),
            type_id: name("type")?,
            version: match object.get("version") {
                Some(Value::Number(number)) => number
                    .as_i64()
                    .filter(|version| *version >= 1)
                    .ok_or_else(|| {
                        params.invalid(format!("items[{index}].version must be 1 or more"))
                    })?,
                _ => {
                    return Err(params.invalid(format!(
                        "items[{index}]: a typing needs version, an integer of 1 or more"
                    )))
                }
            },
            digest: String::new(),
        },
        "fact" => {
            let field = name("field")?;
            let value = object
                .get("value")
                .cloned()
                .ok_or_else(|| params.invalid(format!("items[{index}]: a fact needs a value")))?;
            let bytes = serde_json::to_vec(&value)
                .map_err(|e| params.invalid(format!("items[{index}].value: {e}")))?
                .len();
            if bytes > MAX_FACT_VALUE_BYTES {
                return Err(params.refused(Refusal::new(
                    "fact_value_too_large",
                    format!(
                        "items[{index}].value is {bytes} bytes as JSON; a fact value holds at most {MAX_FACT_VALUE_BYTES}"
                    ),
                )));
            }
            Payload::Fact {
                field,
                value,
                identity,
            }
        }
        "observation" => {
            if observed_at_us.is_none() {
                return Err(
                    params.invalid(format!("items[{index}]: an observation needs observed_at"))
                );
            }
            let check = match object.get("check") {
                None | Some(Value::Null) => None,
                Some(_) => Some(name("check")?),
            };
            let text = match object.get("text") {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) => Some(text.clone()),
                Some(_) => {
                    return Err(params.invalid(format!("items[{index}].text must be a string")))
                }
            };
            let about = match object.get("about") {
                None | Some(Value::Null) => None,
                Some(Value::Array(keys)) if !keys.is_empty() => {
                    if keys.len() > MAX_ABOUT_KEYS {
                        return Err(params.refused(Refusal::new(
                            "about_too_large",
                            format!(
                                "items[{index}].about names {} records; an observation names at most {MAX_ABOUT_KEYS}",
                                keys.len()
                            ),
                        )));
                    }
                    let mut held: Vec<String> = Vec::with_capacity(keys.len());
                    for (at, key) in keys.iter().enumerate() {
                        let Some(key) = key.as_str().filter(|key| !key.trim().is_empty()) else {
                            return Err(params.invalid(format!(
                                "items[{index}].about[{at}] must be a non-empty string"
                            )));
                        };
                        if key.len() > MAX_ABOUT_KEY_BYTES {
                            return Err(params.refused(Refusal::new(
                                "about_too_large",
                                format!(
                                    "items[{index}].about[{at}] is {} bytes; a record key named in about holds at most {MAX_ABOUT_KEY_BYTES}",
                                    key.len()
                                ),
                            )));
                        }
                        if !held.iter().any(|kept| kept == key) {
                            held.push(key.to_owned());
                        }
                    }
                    Some(held)
                }
                Some(_) => {
                    return Err(params.invalid(format!(
                        "items[{index}].about must be a non-empty array of record keys"
                    )))
                }
            };
            let by = match object.get("by") {
                None | Some(Value::Null) => None,
                Some(value) => Some(parse_identity(
                    params,
                    &format!("items[{index}].by"),
                    value,
                )?),
            };
            Payload::Observation {
                by,
                word: name("word")?,
                producer: name("producer")?,
                identity,
                check,
                text,
                about,
            }
        }
        "document" => {
            let issued_by = match object.get("issued_by") {
                None | Some(Value::Null) => None,
                Some(value) => Some(parse_identity(
                    params,
                    &format!("items[{index}].issued_by"),
                    value,
                )?),
            };
            let issued_on = match object.get("issued_on") {
                None | Some(Value::Null) => None,
                Some(_) => Some(name("issued_on")?),
            };
            let form = optional_name("form")?;
            let revision = optional_name("revision")?;
            if revision.is_some() && form.is_none() {
                return Err(params.invalid(format!(
                    "items[{index}].revision is the revision of a form, so it is given only with form"
                )));
            }
            let document_digest = name("digest")?;
            if !is_document_digest(&document_digest) {
                return Err(params.refused(Refusal::new(
                    "digest_shape",
                    format!(
                        "items[{index}].digest {document_digest:?} is not written <algorithm>:<hex>: the algorithm is one of {} in lowercase, and the hex is that algorithm's full output in lowercase",
                        DOCUMENT_DIGEST_ALGORITHMS
                            .iter()
                            .map(|(algorithm, _)| *algorithm)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                )));
            }
            Payload::Document {
                document_type: name("document_type")?,
                reference: name("reference")?,
                digest: document_digest,
                issued_by,
                issued_on,
                form,
                revision,
            }
        }
        _ => {
            let step = optional_name("step")?;
            let act_type = optional_name("act_type")?;
            let by = optional_name("by")?;
            let role = optional_name("role")?;
            let document = optional_name("document")?;
            let document_type = optional_name("document_type")?;
            // A3.6: an act names its step, or its act type and exactly one of the slot and
            // the role it was done by.
            let placed = match (step.is_some(), act_type) {
                (true, Some(_)) => {
                    return Err(params.invalid(format!(
                        "items[{index}]: an act gives step or act_type, not both"
                    )))
                }
                (false, None) => {
                    return Err(
                        params.invalid(format!("items[{index}]: an act needs step or act_type"))
                    )
                }
                (true, None) => {
                    if by.is_some()
                        || role.is_some()
                        || document.is_some()
                        || document_type.is_some()
                    {
                        return Err(params.invalid(format!(
                            "items[{index}]: by, role, document and document_type are given with act_type, in place of step"
                        )));
                    }
                    None
                }
                (false, Some(act_type)) => {
                    if by.is_some() == role.is_some() {
                        return Err(params.invalid(format!(
                            "items[{index}]: an act given by act_type names exactly one of by (a slot) and role"
                        )));
                    }
                    if document.is_some() && document_type.is_some() {
                        return Err(params.invalid(format!(
                            "items[{index}]: an act names its document by document or by document_type, not both"
                        )));
                    }
                    Some(Placed { act_type, by, role })
                }
            };
            Payload::Act {
                step,
                steps: Vec::new(),
                identity,
                placed,
                document,
                document_type,
            }
        }
    };
    prepare(params, payload, key, observed_at_us, change)
}

/// Checks an item against the pinned type before the unit opens.
pub(super) fn check_item(
    params: &Params,
    loaded: &Loaded,
    item: &Prepared,
) -> Result<(), RuntimeError> {
    match &item.payload {
        Payload::Variant { variant } => {
            if !loaded
                .definition
                .variants
                .iter()
                .any(|declared| declared.name == *variant)
            {
                return Err(params.refused(Refusal::new(
                    "unknown_variant",
                    format!(
                        "{}: {} declares no variant {variant}",
                        item.key, loaded.definition.id
                    ),
                )));
            }
        }
        Payload::Binding {
            slot,
            role,
            qualifier,
            ..
        } => {
            // A typed operation's slot gives the role and the qualifier (ADR-222 A15.3).
            if role.is_some() || qualifier.is_some() {
                return Err(params.invalid(format!(
                    "{}: a binding on an operation of a published type takes no role or qualifier; slot {slot} of {} gives them",
                    item.key, loaded.definition.id
                )));
            }
            if loaded.definition.slot(slot).is_none() {
                return Err(params.refused(Refusal::new(
                    "unknown_slot",
                    format!(
                        "{}: {} declares no slot {slot}",
                        item.key, loaded.definition.id
                    ),
                )));
            }
        }
        Payload::Fact {
            field,
            value,
            identity,
        } => {
            // A type that declares its facts takes a fact only about a declared field and
            // subject, with a value of the declared JSON type (ADR-222 A4.2). A fact about an
            // identity is matched to its slot inside the unit, against the bindings read there.
            if let Some(facts) = &loaded.definition.facts {
                let id = &loaded.definition.id;
                if !facts.iter().any(|fact| fact.field == *field) {
                    // `define` writes a declared field in its canonical spelling, so a field
                    // given in another case or spacing is told the spelling the type holds.
                    let reason = match facts.iter().find(|fact| fold(&fact.field) == fold(field)) {
                        Some(declared) => format!(
                            "{}: {id} declares no fact {field}; the declared field is {}",
                            item.key, declared.field
                        ),
                        None => format!("{}: {id} declares no fact {field}", item.key),
                    };
                    return Err(params.refused(Refusal::new("unknown_fact_field", reason)));
                }
                if identity.is_none() {
                    let Some(fact) = facts
                        .iter()
                        .find(|fact| fact.field == *field && fact.slot.is_none())
                    else {
                        return Err(params.refused(Refusal::new(
                            "unknown_fact_field",
                            format!(
                                "{}: {id} declares {field} only about {}, so the fact names the identity it is about",
                                item.key,
                                declared_subjects(facts, field)
                            ),
                        )));
                    };
                    fact.check_value(&item.key, value)
                        .map_err(|refusal| params.refused(refusal))?;
                }
            }
        }
        Payload::Observation {
            word, check, about, ..
        } => {
            let definition = &loaded.definition;
            // A typed operation's status words are its type's (section 6); `about` belongs to
            // the word list of an operation opened with no type (ADR-222 A15.3).
            if about.is_some() {
                return Err(params.invalid(format!(
                    "{}: about is taken only on an operation opened with no type",
                    item.key
                )));
            }
            if !definition.status_words.iter().any(|held| held == word) {
                return Err(params.refused(Refusal::new(
                    "unknown_status_word",
                    format!(
                        "{}: {} declares no status word {word:?}",
                        item.key, definition.id
                    ),
                )));
            }
            if let Some(check) = check {
                let Some(declared) = definition.check(check) else {
                    return Err(params.refused(Refusal::new(
                        "unknown_check",
                        format!(
                            "{}: {} declares no check {check:?}",
                            item.key, definition.id
                        ),
                    )));
                };
                if !declared.results.iter().any(|result| result == word) {
                    return Err(params.refused(Refusal::new(
                        "unknown_check_result",
                        format!(
                            "{}: {word:?} is not a result of check {check:?}, whose results are {}",
                            item.key,
                            declared.results.join(", ")
                        ),
                    )));
                }
            }
        }
        Payload::Act {
            identity,
            placed,
            document,
            document_type,
            ..
        } => {
            // The document an act was done on is named on an operation opened with no type;
            // a typed operation's step gives it (A15.3).
            if document.is_some() || document_type.is_some() {
                return Err(params.invalid(format!(
                    "{}: an act names its document or document_type only on an operation opened with no type; the step of {} gives it",
                    item.key, loaded.definition.id
                )));
            }
            if let Some(Placed { by: Some(by), .. }) = placed {
                if loaded.definition.slot(by).is_none() {
                    return Err(params.refused(Refusal::new(
                        "unknown_slot",
                        format!(
                            "{}: {} declares no slot {by}",
                            item.key, loaded.definition.id
                        ),
                    )));
                }
            }
            // An act placed on several steps is accepted only as an act naming each would be
            // (A3.6).
            for step in item.payload.act_steps() {
                let Some(step_type) = loaded.step_types.get(step) else {
                    return Err(params.refused(Refusal::new(
                        "unknown_step",
                        format!(
                            "{}: {} declares no step {step}",
                            item.key, loaded.definition.id
                        ),
                    )));
                };
                let repeats = loaded
                    .definition
                    .slot(&step_type.by)
                    .is_some_and(|slot| slot.repeats);
                if repeats && identity.is_none() {
                    return Err(params.refused(Refusal::new(
                        "act_identity_required",
                        format!(
                            "{}: step {step} is asked of each identity in {}, so its act names which",
                            item.key, step_type.by
                        ),
                    )));
                }
            }
        }
        // Whether the forms pack has loaded the document's type, and whether the type contains
        // the form it names, is read in `record`, before the unit opens (A8.2, A15.3).
        Payload::Document { .. } => {}
        // A goal is read against the goal list of the operation's namespace in `record`,
        // before the unit opens, as `open` reads its goals.
        Payload::Goal { .. } => {}
        // An operation of a type is not typed again; the typing record that typed it replays
        // (A15.9).
        Payload::Typing { .. } => {
            if loaded.typed_by.as_ref().map(|typed| typed.key.as_str()) != Some(item.key.as_str()) {
                return Err(params.refused(Refusal::new(
                    "operation_typed",
                    format!(
                        "{}: operation {} is already of type {} v{}",
                        item.key,
                        loaded.operation_id,
                        loaded.definition.id,
                        loaded.definition.version
                    ),
                )));
            }
        }
    }
    Ok(())
}

/// Checks an item recorded on an operation opened with no type, before the unit opens, for
/// what needs no read (ADR-222 A15.3). The forms pack's terms, the word list, the goal list
/// and the document types are read in `record`.
pub(super) fn check_untyped_item(params: &Params, item: &Prepared) -> Result<(), RuntimeError> {
    match &item.payload {
        Payload::Binding { role: None, .. } => Err(params.invalid(format!(
            "{}: a binding on an operation opened with no type names the role of its identity",
            item.key
        ))),
        Payload::Variant { .. } => Err(params.invalid(format!(
            "{}: a variant is a variant of a type, and this operation was opened with no type",
            item.key
        ))),
        Payload::Observation { check: Some(_), .. } => Err(params.invalid(format!(
            "{}: a check is declared by a type, and this operation was opened with no type",
            item.key
        ))),
        // An untyped act names its act type in place of a step, and is placed on none (A15.3).
        Payload::Act { step: Some(step), .. } => Err(params.invalid(format!(
            "{}: an operation opened with no type has no step {step}; its act names act_type and by or role",
            item.key
        ))),
        Payload::Binding { .. }
        | Payload::Act { .. }
        | Payload::Fact { .. }
        | Payload::Observation { .. }
        | Payload::Document { .. }
        | Payload::Goal { .. }
        | Payload::Typing { .. } => Ok(()),
    }
}
