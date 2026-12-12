//! Host-selected, bounded public text rules (ADR-182 Amendment 41).

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::ConfigError;

/// Supplied publication field to screen, in title-before-body order.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GitPublicWriteField {
    Title,
    Body,
}

/// One administrator rule. Matching never rewrites the original publication text.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GitPublicWriteRule {
    pub id: String,
    pub fields: Vec<GitPublicWriteField>,
    pub contains: String,
    #[serde(default)]
    pub ascii_case_insensitive: bool,
}

impl fmt::Debug for GitPublicWriteRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Debug may run before validation, when even an id can contain a literal.
        formatter.write_str("GitPublicWriteRule([REDACTED])")
    }
}

fn invalid(index: Option<usize>, field: &str, reason: &'static str) -> ConfigError {
    let mut key = match index {
        Some(index) => format!("public_write_rules[{index}]"),
        None => "public_write_rules".to_owned(),
    };
    if !field.is_empty() {
        key.push('.');
        key.push_str(field);
    }
    ConfigError::InvalidGitWriteConfig {
        key,
        reason: reason.to_owned(),
    }
}

pub(super) fn untrusted() -> ConfigError {
    invalid(
        None,
        "",
        "nonempty rules require an explicitly host-selected configuration file",
    )
}

pub(super) fn validate(rules: &[GitPublicWriteRule]) -> Result<(), ConfigError> {
    if rules.len() > 64 {
        return Err(invalid(None, "", "at most 64 rules are allowed"));
    }
    let mut ids = BTreeSet::new();
    let mut total_bytes = 0usize;
    for (index, rule) in rules.iter().enumerate() {
        let error = |field, reason| invalid(Some(index), field, reason);
        if rule.id.is_empty()
            || rule.id.len() > 64
            || !rule.id.as_bytes()[0].is_ascii_lowercase()
            || !rule
                .id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(error(
                "id",
                "must be 1 to 64 ASCII bytes, start with a lowercase letter, and contain only lowercase letters, digits or underscore",
            ));
        }
        if !ids.insert(&rule.id) {
            return Err(error("id", "must be unique"));
        }
        if rule.fields.is_empty()
            || rule.fields.len() > 2
            || (rule.fields.len() == 2 && rule.fields[0] == rule.fields[1])
        {
            return Err(error(
                "fields",
                "must contain title or body without duplicates",
            ));
        }
        if rule.contains.is_empty() || rule.contains.len() > 1024 || rule.contains.contains('\0') {
            return Err(error(
                "contains",
                "must be 1 to 1024 UTF-8 bytes without NUL",
            ));
        }
        // Each preceding bound makes this addition at most 64 * 1024 bytes.
        total_bytes += rule.contains.len();
        if total_bytes > 64 * 1024 {
            return Err(error(
                "contains",
                "total literal bytes must not exceed 64 KiB",
            ));
        }
    }
    Ok(())
}

pub(super) fn take_rules(
    document: &mut toml::Value,
) -> Result<(Vec<GitPublicWriteRule>, bool), ConfigError> {
    let Some(value) = document
        .get_mut("git_write")
        .and_then(toml::Value::as_table_mut)
        .and_then(|table| table.remove("public_write_rules"))
    else {
        return Ok((Vec::new(), false));
    };
    let toml::Value::Array(entries) = value else {
        return Err(invalid(None, "", "must be a list of rule tables"));
    };
    if entries.len() > 64 {
        return Err(invalid(None, "", "at most 64 rules are allowed"));
    }
    let rules = entries
        .into_iter()
        .enumerate()
        .map(|(index, value)| {
            value.try_into().map_err(|_: toml::de::Error| {
                invalid(Some(index), "", "unknown, missing or invalid rule field")
            })
        })
        .collect::<Result<Vec<GitPublicWriteRule>, _>>()?;
    validate(&rules)?;
    Ok((rules, true))
}

/// Replace the whole parser cause, including its retained input and Debug output.
/// Syntax errors cannot safely establish whether the malformed file contains rules.
pub(super) fn safe_parse_error(raw: &str, error: &toml::de::Error) -> toml::de::Error {
    let location = error.span().map(|span| {
        let prefix = &raw.as_bytes()[..span.start.min(raw.len())];
        let line = prefix.iter().filter(|&&byte| byte == b'\n').count() + 1;
        let column = prefix
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(prefix.len() + 1, |newline| prefix.len() - newline);
        format!(" at line {line}, column {column}")
    });
    // Preserve this established syntax category without copying a key or snippet.
    let reason = if error.message().starts_with("invalid table header") {
        "invalid table header"
    } else {
        "invalid syntax or field type; configuration values are omitted"
    };
    <toml::de::Error as serde::de::Error>::custom(format!(
        "TOML parse error{}\n{reason}",
        location.unwrap_or_default()
    ))
}

pub(super) fn safe_policy_error(error: ConfigError, raw: &str, had_rules: bool) -> ConfigError {
    if !had_rules {
        return error;
    }
    match error {
        ConfigError::SchemaParse { path, key, source } => ConfigError::SchemaParse {
            path,
            key,
            source: Box::new(safe_parse_error(raw, &source)),
        },
        other => other,
    }
}

#[cfg(test)]
#[path = "engine_config_git_public_write_tests.rs"]
mod tests;
