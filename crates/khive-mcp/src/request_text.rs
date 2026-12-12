//! Writing a parsed request back as request text that parses to the same
//! operations.

use std::fmt;

use khive_request::{
    parse_request, value_nesting_within_limit, ArgValue, ExecutionMode, ParsedOp, ParsedRequest,
    NESTING_DEPTH_LIMIT,
};
use serde_json::Value;

/// Why a slice of a parsed request cannot be written back as request text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    /// A tool name that is not `verb` or `pack.verb` of identifiers.
    Tool(String),
    /// An argument name that is not an identifier.
    ArgName(String),
    /// A string that starts with a backslash before a `$prev` form. The request
    /// language reads that backslash as the escape that keeps `$prev` literal,
    /// so the string itself has no spelling.
    BackslashPrevString,
    /// A value nested deeper than the request language accepts.
    TooDeep,
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tool(tool) => write!(f, "tool name {tool:?} cannot be written in a request"),
            Self::ArgName(name) => {
                write!(f, "argument name {name:?} cannot be written in a request")
            }
            Self::BackslashPrevString => f.write_str(
                "a string that starts with a backslash before $prev cannot be written in a request",
            ),
            Self::TooDeep => write!(
                f,
                "an argument nests deeper than {NESTING_DEPTH_LIMIT} levels"
            ),
        }
    }
}

/// Writes one unit (one operation, or a chain of them) as request text that
/// parses back to the same operations.
pub fn render_unit(ops: &[ParsedOp]) -> Result<String, RenderError> {
    let mut out = String::new();
    for (position, op) in ops.iter().enumerate() {
        if position > 0 {
            out.push_str(" | ");
        }
        render_op(op, &mut out)?;
    }
    Ok(out)
}

fn render_op(op: &ParsedOp, out: &mut String) -> Result<(), RenderError> {
    let mut parts = op.tool.split('.');
    let writable = match (parts.next(), parts.next(), parts.next()) {
        (Some(verb), None, None) => is_identifier(verb),
        (Some(pack), Some(verb), None) => is_identifier(pack) && is_identifier(verb),
        _ => false,
    };
    if !writable {
        return Err(RenderError::Tool(op.tool.clone()));
    }
    out.push_str(&op.tool);
    out.push('(');
    for (position, (name, arg)) in op.args.iter().enumerate() {
        if !is_identifier(name) {
            return Err(RenderError::ArgName(name.clone()));
        }
        if position > 0 {
            out.push_str(", ");
        }
        out.push_str(name);
        out.push('=');
        render_arg(arg, out)?;
    }
    out.push(')');
    Ok(())
}

/// The request language's identifier: an ASCII letter or `_`, then ASCII
/// letters, digits and `_`.
fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn render_arg(arg: &ArgValue, out: &mut String) -> Result<(), RenderError> {
    match arg {
        ArgValue::Value(value) => {
            if !value_nesting_within_limit(value, NESTING_DEPTH_LIMIT) {
                return Err(RenderError::TooDeep);
            }
            render_value(value, out)
        }
        // The quoted form keeps the path byte for byte: the parser promotes a
        // quoted `$prev`, `$prev.<path>` or `$prev[<n>]<path>` string to the
        // reference with that same path.
        ArgValue::PrevRef { path } => {
            let separator = if path.is_empty() || path.starts_with('[') {
                ""
            } else {
                "."
            };
            push_json_string(&format!("$prev{separator}{path}"), out);
            Ok(())
        }
        ArgValue::Array(elements) => {
            out.push('[');
            for (position, element) in elements.iter().enumerate() {
                if position > 0 {
                    out.push(',');
                }
                render_arg(element, out)?;
            }
            out.push(']');
            Ok(())
        }
        ArgValue::Object(pairs) => {
            out.push('{');
            for (position, (key, value)) in pairs.iter().enumerate() {
                if position > 0 {
                    out.push(',');
                }
                push_json_string(key, out);
                out.push(':');
                render_arg(value, out)?;
            }
            out.push('}');
            Ok(())
        }
    }
}

fn render_value(value: &Value, out: &mut String) -> Result<(), RenderError> {
    match value {
        Value::String(text) => render_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (position, item) in items.iter().enumerate() {
                if position > 0 {
                    out.push(',');
                }
                render_value(item, out)?;
            }
            out.push(']');
            Ok(())
        }
        Value::Object(map) => {
            out.push('{');
            for (position, (key, item)) in map.iter().enumerate() {
                if position > 0 {
                    out.push(',');
                }
                push_json_string(key, out);
                out.push(':');
                render_value(item, out)?;
            }
            out.push('}');
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {
            out.push_str(&value.to_string());
            Ok(())
        }
    }
}

/// A string literal. The parser turns a quoted `$prev` form into a reference,
/// and a quoted backslash before one into the literal without the backslash,
/// so a literal `$prev` form is written with that backslash.
fn render_string(text: &str, out: &mut String) -> Result<(), RenderError> {
    if is_prev_form(text) {
        push_json_string(&format!("\\{text}"), out);
    } else if text.strip_prefix('\\').is_some_and(is_prev_form) {
        return Err(RenderError::BackslashPrevString);
    } else {
        push_json_string(text, out);
    }
    Ok(())
}

fn is_prev_form(text: &str) -> bool {
    text == "$prev" || text.starts_with("$prev.") || text.starts_with("$prev[")
}

fn push_json_string(text: &str, out: &mut String) {
    out.push_str(&Value::String(text.to_owned()).to_string());
}

/// Writes a whole request (one operation, a chain, or a batch of units) as
/// request text that parses back to the same operations and mode.
pub fn render_request(request: &ParsedRequest) -> Result<String, RenderError> {
    let units = request
        .ranges
        .iter()
        .map(|range| render_unit(&request.ops[range.clone()]))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(if request.mode == ExecutionMode::Parallel {
        format!("[{}]", units.join(", "))
    } else {
        units.join(" | ")
    })
}

/// Gives every operation of `ops` that names no `namespace` the argument
/// `namespace=<namespace>`, and writes the request back as text. An operation's
/// own `namespace` argument, whatever its value, is kept. The operator's
/// namespace on an invoking surface is forwarded this way (ADR-007 Rule 0).
pub fn fill_absent_namespace(ops: &str, namespace: &str) -> Result<String, String> {
    let mut request = parse_request(ops).map_err(|error| error.to_string())?;
    for op in &mut request.ops {
        op.args
            .entry("namespace".to_owned())
            .or_insert_with(|| ArgValue::Value(Value::String(namespace.to_owned())));
    }
    render_request(&request).map_err(|error| error.to_string())
}
