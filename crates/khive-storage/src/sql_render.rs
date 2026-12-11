//! Lexical renderer for pack SQL statements written once for SQLite and Postgres.
//!
//! Pack SQL writes tables as `{schema}.<table>` and positional parameters as
//! 1-based `?N` placeholders. [`render_sql`] rewrites those tokens for the
//! chosen [`SqlDialect`] while leaving single-quoted string literals (with
//! `''` escapes, plus backslash escapes in Postgres `E'...'`/`e'...'` escape
//! strings), double-quoted identifiers (with `""` escapes), `--` line
//! comments, nested `/* ... */` block comments, and Postgres dollar-quoted
//! bodies (`$$...$$` and `$tag$...$tag$`) untouched.

use std::fmt::Write as _;

use thiserror::Error;

use crate::SqlDialect;

/// Why a pack SQL statement could not be rendered for a dialect.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SqlRenderError {
    /// A `?` outside strings, identifiers and comments was not followed by a
    /// 1-based parameter number.
    #[error("bare '?' placeholder without a parameter number at byte {offset}")]
    BarePlaceholder { offset: usize },
    /// `?0` is refused because placeholders are 1-based (`?1`, `?2`, ...).
    #[error("placeholder '?0' is invalid; parameter numbers start at 1 (at byte {offset})")]
    ZeroPlaceholder { offset: usize },
    /// A `?N` parameter number exceeded `u32::MAX`.
    #[error("placeholder number overflows u32 at byte {offset}")]
    PlaceholderOverflow { offset: usize },
    /// `{schema}` appeared without a trailing `.` qualifier.
    #[error("'{{schema}}' must be followed by '.' at byte {offset}")]
    UnqualifiedSchemaPlaceholder { offset: usize },
    /// Rendering `{schema}.` for Postgres requires a non-empty schema name.
    #[error("Postgres rendering of '{{schema}}.' requires a non-empty schema name")]
    MissingSchema,
    /// A single-quoted string literal reached end of input without closing.
    #[error("unterminated single-quoted string literal starting at byte {offset}")]
    UnterminatedStringLiteral { offset: usize },
    /// A double-quoted identifier reached end of input without closing.
    #[error("unterminated double-quoted identifier starting at byte {offset}")]
    UnterminatedQuotedIdentifier { offset: usize },
    /// A `/* ... */` block comment reached end of input without closing.
    #[error("unterminated block comment starting at byte {offset}")]
    UnterminatedBlockComment { offset: usize },
    /// A dollar-quoted body (`$$...$$` or `$tag$...$tag$`) reached end of input
    /// without its closing delimiter.
    #[error("unterminated dollar-quoted literal starting at byte {offset}")]
    UnterminatedDollarQuote { offset: usize },
}

/// Quote a Postgres identifier in double quotes, doubling any embedded quotes.
pub fn quote_postgres_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Render a pack SQL statement for `dialect`.
///
/// - For [`SqlDialect::Sqlite`], `{schema}.` is removed and `?N` stays `?N`.
/// - For [`SqlDialect::Postgres`], `{schema}` becomes the double-quoted
///   `schema` name (embedded double quotes doubled) and `?N` becomes `$N`.
///   The caller is expected to have validated `schema`.
pub fn render_sql(
    sql: &str,
    dialect: SqlDialect,
    schema: Option<&str>,
) -> Result<String, SqlRenderError> {
    let quoted_schema = match dialect {
        SqlDialect::Sqlite => None,
        SqlDialect::Postgres => schema.filter(|s| !s.is_empty()).map(quote_postgres_ident),
    };

    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        match bytes[i] {
            b'\'' => {
                let start = i;
                let escape_string = is_escape_string_quote(bytes, start);
                i += 1;
                loop {
                    if i >= len {
                        return Err(SqlRenderError::UnterminatedStringLiteral { offset: start });
                    }
                    if escape_string && bytes[i] == b'\\' {
                        i += 1;
                        if let Some(ch) = sql[i..].chars().next() {
                            i += ch.len_utf8();
                        }
                    } else if bytes[i] == b'\'' {
                        if bytes.get(i + 1) == Some(&b'\'') {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                out.push_str(&sql[start..i]);
            }
            b'"' => {
                let start = i;
                i += 1;
                loop {
                    if i >= len {
                        return Err(SqlRenderError::UnterminatedQuotedIdentifier { offset: start });
                    }
                    if bytes[i] == b'"' {
                        if bytes.get(i + 1) == Some(&b'"') {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                out.push_str(&sql[start..i]);
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                let start = i;
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                if i < len && bytes[i] == b'\n' {
                    i += 1;
                }
                out.push_str(&sql[start..i]);
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let start = i;
                i += 2;
                let mut depth = 1usize;
                while depth > 0 {
                    if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                    } else if i >= len {
                        return Err(SqlRenderError::UnterminatedBlockComment { offset: start });
                    } else {
                        i += 1;
                    }
                }
                out.push_str(&sql[start..i]);
            }
            b'$' => {
                if let Some(tag_end) = match_dollar_quote_tag(sql, i) {
                    let delim = &sql[i..tag_end];
                    let Some(rel_close) = sql[tag_end..].find(delim) else {
                        return Err(SqlRenderError::UnterminatedDollarQuote { offset: i });
                    };
                    let end = tag_end + rel_close + delim.len();
                    out.push_str(&sql[i..end]);
                    i = end;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            b'{' if sql[i..].starts_with("{schema}") => {
                const TOKEN_LEN: usize = "{schema}".len();
                if bytes.get(i + TOKEN_LEN) != Some(&b'.') {
                    return Err(SqlRenderError::UnqualifiedSchemaPlaceholder { offset: i });
                }
                match dialect {
                    SqlDialect::Sqlite => {}
                    SqlDialect::Postgres => {
                        let Some(ref quoted) = quoted_schema else {
                            return Err(SqlRenderError::MissingSchema);
                        };
                        out.push_str(quoted);
                        out.push('.');
                    }
                }
                i += TOKEN_LEN + 1;
            }
            b'?' => {
                let mut j = i + 1;
                while j < len && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j == i + 1 {
                    return Err(SqlRenderError::BarePlaceholder { offset: i });
                }
                let digits = &sql[i + 1..j];
                let index: u32 = digits
                    .parse()
                    .map_err(|_| SqlRenderError::PlaceholderOverflow { offset: i })?;
                if index == 0 {
                    return Err(SqlRenderError::ZeroPlaceholder { offset: i });
                }
                match dialect {
                    SqlDialect::Sqlite => {
                        let _ = write!(out, "?{index}");
                    }
                    SqlDialect::Postgres => {
                        let _ = write!(out, "${index}");
                    }
                }
                i = j;
            }
            b'-' | b'/' | b'{' => {
                out.push(bytes[i] as char);
                i += 1;
            }
            _ => {
                let start = i;
                i += 1;
                while i < len
                    && !matches!(bytes[i], b'\'' | b'"' | b'-' | b'/' | b'$' | b'{' | b'?')
                {
                    i += 1;
                }
                out.push_str(&sql[start..i]);
            }
        }
    }

    Ok(out)
}

/// Return whether the `'` at `quote_offset` opens a Postgres escape string
/// (`E'...'` or `e'...'`) whose prefix is not part of a longer identifier.
fn is_escape_string_quote(bytes: &[u8], quote_offset: usize) -> bool {
    if quote_offset == 0 || !matches!(bytes[quote_offset - 1], b'E' | b'e') {
        return false;
    }
    if quote_offset >= 2 {
        let prev = bytes[quote_offset - 2];
        if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'$' || prev >= 0x80 {
            return false;
        }
    }
    true
}

/// If `sql[start..]` begins a Postgres dollar-quote delimiter (`$$` or
/// `$tag$`), return the byte offset immediately after the closing `$`.
fn match_dollar_quote_tag(sql: &str, start: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    if start > 0 {
        let prev = bytes[start - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' || prev >= 0x80 {
            return None;
        }
    }
    let mut pos = start + 1;
    if bytes.get(pos) == Some(&b'$') {
        return Some(pos + 1);
    }
    let mut chars = sql[pos..].chars();
    let first = chars.next()?;
    if !(first.is_alphabetic() || first == '_') {
        return None;
    }
    pos += first.len_utf8();
    for ch in chars {
        if ch == '$' {
            return Some(pos + 1);
        }
        if ch.is_alphanumeric() || ch == '_' {
            pos += ch.len_utf8();
        } else {
            return None;
        }
    }
    None
}

#[cfg(test)]
#[path = "sql_render_tests.rs"]
mod tests;
