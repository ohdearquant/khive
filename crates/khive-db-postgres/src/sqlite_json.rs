//! SQLite's `json_extract` and `json_type` over a JSON text column, in Postgres.
//!
//! `json_extract` gives an SQL value whose storage class follows the JSON: NULL for a missing
//! path or JSON null, a number for a number, 1 or 0 for a boolean, text for a string, and the
//! stored JSON text for an object or array. SQLite orders the classes NULL, numbers, text,
//! blob, compares two values of different classes by that order alone, and compares text
//! byte by byte. The expressions here keep those rules. The column is read as `json`, which
//! keeps the stored text of an object or array, so that text compares as SQLite's does for
//! the compact JSON the writers store. A stored value that is not valid JSON fails the read.

use std::cmp::Ordering;

use khive_storage::SqlValue;

use crate::params::Params;

/// A comparison operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cmp {
    Eq,
    Ne,
    Lt,
    Lte,
    Gt,
    Gte,
}

impl Cmp {
    fn sql(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Ne => "<>",
            Self::Lt => "<",
            Self::Lte => "<=",
            Self::Gt => ">",
            Self::Gte => ">=",
        }
    }

    /// Whether the comparison holds between values ordered as `ordering`.
    pub(crate) fn holds(self, ordering: Ordering) -> bool {
        match self {
            Self::Eq => ordering == Ordering::Equal,
            Self::Ne => ordering != Ordering::Equal,
            Self::Lt => ordering == Ordering::Less,
            Self::Lte => ordering != Ordering::Greater,
            Self::Gt => ordering == Ordering::Greater,
            Self::Gte => ordering != Ordering::Less,
        }
    }
}

fn constant(value: bool) -> String {
    if value { "TRUE" } else { "FALSE" }.to_owned()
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

/// The value at one path of a JSON text column, as `json`; SQL NULL when the path is missing.
pub(crate) struct JsonAt(String);

impl JsonAt {
    /// The value at `keys`, the keys of a path [`json_path_keys`] accepted.
    ///
    /// SQLite reads every segment as an object key, and `#>` reads an all-digit segment as an
    /// array index when the value it steps into is an array. So each all-digit step is taken only
    /// from an object; from anything else the path is missing, as in SQLite.
    pub(crate) fn new(column: &str, keys: Vec<String>, params: &mut Params) -> Self {
        let guards: Vec<String> = keys
            .iter()
            .enumerate()
            .filter(|(_, key)| key.bytes().all(|byte| byte.is_ascii_digit()))
            .map(|(at, _)| {
                let parent = params.texts(keys[..at].to_vec());
                format!("json_typeof({column}::json #> {parent}) = 'object'")
            })
            .collect();
        let value = format!("{column}::json #> {}", params.texts(keys));
        if guards.is_empty() {
            Self(format!("({value})"))
        } else {
            Self(format!(
                "(CASE WHEN {} THEN {value} END)",
                guards.join(" AND ")
            ))
        }
    }

    /// `json_typeof` of the value: NULL when the path is missing, `'null'` for JSON null.
    fn kind(&self) -> String {
        format!("json_typeof({})", self.0)
    }

    /// SQLite's `json_type(...) IS NULL`: the path is missing.
    pub(crate) fn is_missing(&self) -> String {
        format!("({} IS NULL)", self.kind())
    }

    /// SQLite's `json_extract(...) IS NULL`: a missing path or JSON null.
    pub(crate) fn is_null(&self) -> String {
        let kind = self.kind();
        format!("({kind} IS NULL OR {kind} = 'null')")
    }

    /// SQLite's `ifnull(json_type(...), '') = 'text'`, never NULL.
    pub(crate) fn is_string(&self) -> String {
        format!("COALESCE({} = 'string', FALSE)", self.kind())
    }

    /// The value of a JSON string, NULL for anything else.
    pub(crate) fn string(&self) -> String {
        format!(
            "(CASE {} WHEN 'string' THEN {} #>> '{{}}' END)",
            self.kind(),
            self.0
        )
    }

    /// SQLite's `json_type(...) = name` for one of the names `json_type` returns; any other
    /// name matches nothing.
    pub(crate) fn has_sqlite_type(&self, name: &str) -> String {
        let kind = self.kind();
        let at = &self.0;
        match name {
            "true" | "false" => format!("({kind} = 'boolean' AND {at}::text = '{name}')"),
            "integer" => format!("({kind} = 'number' AND {at}::text ~ '^-?[0-9]+$')"),
            "real" => format!("({kind} = 'number' AND {at}::text !~ '^-?[0-9]+$')"),
            "text" => format!("({kind} = 'string')"),
            "array" | "object" | "null" => format!("({kind} = '{name}')"),
            _ => "FALSE".to_owned(),
        }
    }

    /// The numeric value of a JSON number or boolean (as 1 or 0), NULL for anything else.
    fn number(&self) -> String {
        format!(
            "(CASE {kind} WHEN 'number' THEN ({at} #>> '{{}}')::numeric \
             WHEN 'boolean' THEN (CASE WHEN {at}::text = 'true' THEN 1 ELSE 0 END)::numeric END)",
            kind = self.kind(),
            at = self.0
        )
    }

    /// The text SQLite gives a string, object or array, NULL for anything else.
    fn text(&self) -> String {
        format!(
            "(CASE {kind} WHEN 'string' THEN {at} #>> '{{}}' \
             WHEN 'object' THEN {at}::text WHEN 'array' THEN {at}::text END)",
            kind = self.kind(),
            at = self.0
        )
    }

    /// SQLite's `json_extract(...) <cmp> value`, true or false and never NULL. An SQL NULL
    /// value compares as nothing and binds no parameter.
    pub(crate) fn compare(&self, cmp: Cmp, value: &SqlValue, params: &mut Params) -> String {
        enum Class {
            Number { rhs: String, float: bool },
            Text(String),
            Blob,
        }
        let class = match value {
            SqlValue::Null => return "FALSE".to_owned(),
            SqlValue::Bool(value) => Class::Number {
                rhs: params.int(i64::from(*value)),
                float: false,
            },
            SqlValue::Integer(value) => Class::Number {
                rhs: params.int(*value),
                float: false,
            },
            SqlValue::Timestamp(value) => Class::Number {
                rhs: params.int(value.timestamp_micros()),
                float: false,
            },
            SqlValue::Float(value) => Class::Number {
                rhs: params.float(*value),
                float: true,
            },
            SqlValue::Text(value) => Class::Text(params.text(value.clone())),
            SqlValue::Json(value) => Class::Text(params.text(value.to_string())),
            SqlValue::Uuid(value) => Class::Text(params.text(value.to_string())),
            SqlValue::Blob(_) => Class::Blob,
        };
        let op = cmp.sql();
        let number_arm = match &class {
            Class::Number { rhs, float: false } => format!("{} {op} {rhs}", self.number()),
            Class::Number { rhs, float: true } => {
                format!("({})::float8 {op} {rhs}", self.number())
            }
            Class::Text(_) | Class::Blob => constant(cmp.holds(Ordering::Less)),
        };
        let text_arm = match &class {
            Class::Number { .. } => constant(cmp.holds(Ordering::Greater)),
            Class::Text(rhs) => format!("{} COLLATE \"C\" {op} {rhs}", self.text()),
            Class::Blob => constant(cmp.holds(Ordering::Less)),
        };
        let kind = self.kind();
        format!(
            "(CASE WHEN {kind} IN ('number', 'boolean') THEN {number_arm} \
             WHEN {kind} IN ('string', 'object', 'array') THEN {text_arm} ELSE FALSE END)"
        )
    }

    /// SQLite's `json_extract(...) >= low AND json_extract(...) < high` for text bounds:
    /// strings, objects and arrays compare by their text; numbers sort below any text.
    pub(crate) fn text_between(&self, low: &str, high: &str) -> String {
        let text = self.text();
        format!("({text} COLLATE \"C\" >= {low} AND {text} COLLATE \"C\" < {high})")
    }

    /// SQLite's `json_type(...) = 'text' AND json_extract(...) >= low`.
    pub(crate) fn string_at_least(&self, low: &str) -> String {
        format!("({} COLLATE \"C\" >= {low})", self.string())
    }

    /// SQLite's `substr(json_extract(...), 1, instr(json_extract(...), ':')) = prefix`: the
    /// text up to and including its first colon equals `prefix`.
    pub(crate) fn colon_bucket(&self, prefix: &str) -> String {
        let text = self.text();
        format!("(left({text}, strpos({text}, ':')) = {prefix})")
    }

    /// The keys of SQLite's `ORDER BY json_extract(...) <direction>`: the storage class with
    /// NULL lowest, then the number, then the text by bytes.
    pub(crate) fn order_key(&self, direction: &str) -> String {
        let kind = self.kind();
        format!(
            "(CASE WHEN {kind} IN ('number', 'boolean') THEN 1 \
             WHEN {kind} IN ('string', 'object', 'array') THEN 2 ELSE 0 END) {direction}, \
             {number} {direction}, {text} COLLATE \"C\" {direction}",
            number = self.number(),
            text = self.text()
        )
    }
}

#[cfg(test)]
#[path = "sqlite_json_tests.rs"]
mod tests;
