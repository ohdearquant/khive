//! Reading the arguments of a forms verb.

use khive_runtime::RuntimeError;
use serde_json::{Map, Value};

use crate::store::{invalid, scalar};

pub(crate) type Args = Map<String, Value>;

/// The top-level members of a form document, as forms.load's help lists them.
pub(super) const DOCUMENT_MEMBERS: &[&str] = &[
    "form_id",
    "revision",
    "title",
    "printed_number",
    "printed_edition",
    "source",
    "document_type",
    "issuer",
    "terms",
    "purposes",
    "subjects",
    "fields",
    "sections",
    "items",
    "rules",
    "relations",
    "constraints",
];

/// Typed readers share the same shape checks for ordinary argument objects
/// and the closed set of top-level members of a form being loaded.
pub(crate) trait Members {
    fn member(&self, key: &str) -> Result<Option<&Value>, RuntimeError>;
}

impl Members for Args {
    fn member(&self, key: &str) -> Result<Option<&Value>, RuntimeError> {
        Ok(self.get(key))
    }
}

/// A reference reads as what it refers to, so a map looked up by key in a
/// map of maps is read the same as the map itself.
impl<T: Members + ?Sized> Members for &T {
    fn member(&self, key: &str) -> Result<Option<&Value>, RuntimeError> {
        (**self).member(key)
    }
}

/// The underlying map stays private, so an optional read cannot silently
/// treat a misspelled or undeclared member as absent.
pub(super) struct LoadDocument<'a>(&'a Args);

impl<'a> LoadDocument<'a> {
    pub(super) fn new(args: &'a Args) -> Self {
        Self(args)
    }

    pub(super) fn validate(&self) -> Result<(), RuntimeError> {
        for name in self.0.keys() {
            Self::check_name(name)?;
        }
        Ok(())
    }

    fn check_name(name: &str) -> Result<(), RuntimeError> {
        if !DOCUMENT_MEMBERS.contains(&name) {
            return Err(invalid(format!(
                "document has unknown member {name}; a form document takes {}",
                DOCUMENT_MEMBERS.join(", ")
            )));
        }
        Ok(())
    }
}

impl Members for LoadDocument<'_> {
    fn member(&self, key: &str) -> Result<Option<&Value>, RuntimeError> {
        Self::check_name(key)?;
        Ok(self.0.get(key))
    }
}

/// Printed form identifiers retain their exact text, including an empty string.
pub(crate) fn validate_printed_identifiers(args: &impl Members) -> Result<(), RuntimeError> {
    for key in ["printed_number", "printed_edition"] {
        if let Some(value) = args.member(key)? {
            if !value.is_null() && !value.is_string() {
                return Err(invalid(format!("{key} must be a string")));
            }
        }
    }
    Ok(())
}

pub(crate) fn args(params: Value) -> Result<Args, RuntimeError> {
    match params {
        Value::Object(map) => Ok(map),
        Value::Null => Ok(Map::new()),
        _ => Err(invalid("the arguments must be an object")),
    }
}

pub(crate) fn opt_text(args: &impl Members, key: &str) -> Result<Option<String>, RuntimeError> {
    match args.member(key)? {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match scalar(value) {
            Some(text) if !text.trim().is_empty() => Ok(Some(text.trim().to_owned())),
            _ => Err(invalid(format!("{key} must be a non-empty string"))),
        },
    }
}

pub(crate) fn text(args: &impl Members, key: &str) -> Result<String, RuntimeError> {
    opt_text(args, key)?.ok_or_else(|| invalid(format!("{key} is required")))
}

pub(crate) fn object<'a>(
    args: &'a impl Members,
    key: &str,
) -> Result<Option<&'a Args>, RuntimeError> {
    match args.member(key)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => Err(invalid(format!("{key} must be an object"))),
    }
}

pub(crate) fn list<'a>(args: &'a impl Members, key: &str) -> Result<&'a [Value], RuntimeError> {
    match args.member(key)? {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(invalid(format!("{key} must be a list"))),
    }
}

pub(crate) fn string_list(args: &impl Members, key: &str) -> Result<Vec<String>, RuntimeError> {
    list(args, key)?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| invalid(format!("each entry of {key} must be a non-empty string")))
        })
        .collect()
}

pub(crate) fn entry<'a>(value: &'a Value, what: &str) -> Result<&'a Args, RuntimeError> {
    value
        .as_object()
        .ok_or_else(|| invalid(format!("each {what} must be an object")))
}

pub(crate) fn one_of(value: String, key: &str, allowed: &[&str]) -> Result<String, RuntimeError> {
    if allowed.contains(&value.as_str()) {
        Ok(value)
    } else {
        Err(invalid(format!(
            "{key} must be one of {}; got \"{value}\"",
            allowed.join(", ")
        )))
    }
}

/// A printed number such as a page or an order; a string of digits is accepted.
pub(crate) fn number(args: &Args, key: &str) -> Result<Value, RuntimeError> {
    match args.get(key) {
        Some(Value::Number(n)) => Ok(Value::Number(n.clone())),
        Some(Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| invalid(format!("{key} must be a number; got \"{s}\""))),
        None | Some(Value::Null) => Err(invalid(format!("{key} is required"))),
        Some(_) => Err(invalid(format!("{key} must be a number"))),
    }
}
