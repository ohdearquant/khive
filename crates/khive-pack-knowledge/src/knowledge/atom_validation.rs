use std::collections::HashSet;
use std::sync::Arc;

use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};
use khive_runtime::{NamespaceToken, RuntimeError};
use khive_storage::{SqlAccess, SqlDialect, SqlReader, SqlValue};
use serde_json::{json, Value};

use super::schema::AtomWrite;
use super::util::{has_domain_mirror_tag, row_i64, row_str, sql_err};
use crate::queries::{self, Query};

/// Existing atom ID, or no row for a new slug. Reads never allocate a new identity.
pub(super) async fn target(
    reader: &mut dyn SqlReader,
    dialect: SqlDialect,
    namespace: &str,
    atom: &AtomWrite,
) -> Result<Option<String>, RuntimeError> {
    target_inner(reader, dialect, namespace, atom, false).await
}

pub(super) async fn target_for_admission(
    reader: &mut dyn SqlReader,
    dialect: SqlDialect,
    namespace: &str,
    atom: &AtomWrite,
) -> Result<Option<String>, RuntimeError> {
    target_inner(reader, dialect, namespace, atom, true).await
}

async fn target_inner(
    reader: &mut dyn SqlReader,
    dialect: SqlDialect,
    namespace: &str,
    atom: &AtomWrite,
    typed_storage: bool,
) -> Result<Option<String>, RuntimeError> {
    let storage_error = |context: &str, error: khive_storage::StorageError| {
        if typed_storage {
            RuntimeError::Storage(error)
        } else {
            sql_err(context, error)
        }
    };
    let input = match atom {
        AtomWrite::Upsert(input) => input,
        AtomWrite::PropertiesOnly(input) => {
            let id = input.id.to_string();
            let domain = reader
                .query_row(queries::statement(
                    Query::TargetDomainProbe,
                    dialect,
                    vec![SqlValue::Text(id.clone())],
                ))
                .await
                .map_err(|error| storage_error("upsert_atoms domain lookup", error))?;
            if domain.is_some() {
                return Err(RuntimeError::InvalidInput(
                    "properties-only target is a domain; use domain verbs instead".into(),
                ));
            }
            let row = reader
                .query_row(queries::statement(
                    Query::TargetAtomTags,
                    dialect,
                    vec![SqlValue::Text(id.clone())],
                ))
                .await
                .map_err(|error| storage_error("upsert_atoms id lookup", error))?
                .ok_or_else(|| RuntimeError::NotFound(format!("atom not found: {id}")))?;
            if has_domain_mirror_tag(&row_str(&row, "tags").unwrap_or_default()) {
                return Err(RuntimeError::InvalidInput(
                    "properties-only target is a domain mirror; use domain verbs instead".into(),
                ));
            }
            return Ok(Some(id));
        }
    };
    let slug = input.slug.trim();
    // Tombstones and domain mirrors still own the unique namespace/slug entry.
    let existing = reader
        .query_row(queries::statement(
            Query::TargetAtomSlugProbe,
            dialect,
            vec![
                SqlValue::Text(namespace.to_owned()),
                SqlValue::Text(slug.to_owned()),
            ],
        ))
        .await
        .map_err(|error| storage_error("upsert_atoms lookup", error))?;
    let Some(row) = existing else {
        return Ok(None);
    };
    if has_domain_mirror_tag(&row_str(&row, "tags").unwrap_or_default()) {
        return Err(RuntimeError::InvalidInput(format!(
            "atom slug {slug:?} collides with a domain mirror; use upsert_domains instead"
        )));
    }
    if row_i64(&row, "deleted_at").is_some() {
        return Err(RuntimeError::InvalidInput(format!(
            "atom slug {slug:?} was previously deleted; choose a new slug"
        )));
    }
    row_str(&row, "id")
        .map(Some)
        .ok_or_else(|| RuntimeError::Internal("missing id in existing atom row".into()))
}

pub(super) async fn dry_run(
    sql: &Arc<dyn SqlAccess>,
    token: &NamespaceToken,
    atoms: &[AtomWrite],
    preserve_content_whitespace: bool,
) -> Result<Value, RuntimeError> {
    let dialect = sql.dialect();
    let mut failures: Vec<_> = atoms
        .iter()
        .enumerate()
        .map(|(index, atom)| {
            super::refusal::validate_submission(atom, index, preserve_content_whitespace).err()
        })
        .collect();
    if failures.iter().any(Option::is_none) {
        let mut reader = sql
            .reader()
            .await
            .map_err(|error| sql_err("upsert_atoms reader", error))?;
        let mut slugs = HashSet::new();
        for (index, atom) in atoms.iter().enumerate() {
            if failures[index].is_some() {
                continue;
            }
            if let AtomWrite::Upsert(input) = atom {
                if slugs.contains(input.slug.trim()) {
                    continue;
                }
            }
            match target(reader.as_mut(), dialect, token.namespace().as_str(), atom).await {
                Ok(_) => {
                    if let AtomWrite::Upsert(input) = atom {
                        slugs.insert(input.slug.trim().to_owned());
                    }
                }
                Err(error @ (RuntimeError::InvalidInput(_) | RuntimeError::NotFound(_))) => {
                    failures[index] = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
    }
    let would_refuse_batch = failures.iter().any(Option::is_some);
    let results: Vec<_> = atoms
        .iter()
        .zip(failures)
        .enumerate()
        .map(|(index, (atom, error))| verdict(atom, index, error))
        .collect();
    Ok(json!({"dry_run":true,"would_refuse_batch":would_refuse_batch,"results":results}))
}

fn masked(value: &str) -> String {
    mask_for_redaction_surface(RedactionSurface::GateProbe, value).into_owned()
}

fn verdict(atom: &AtomWrite, index: usize, error: Option<RuntimeError>) -> Value {
    let mut result = json!({"index":index,"would_refuse":error.is_some(),"identity_masked":false,
        "reason":null,"detector":null,"trigger":null,"masked":null,"location":null,"message":null});
    match atom {
        AtomWrite::Upsert(input) => {
            let slug = input.slug.trim();
            let identity = masked(slug);
            result["identity_masked"] = json!(identity != slug);
            result["slug"] = json!(identity);
        }
        AtomWrite::PropertiesOnly(input) => result["id"] = json!(input.id.to_string()),
    }
    if let Some(error) = error {
        result["message"] = json!(masked(&error.to_string()));
        match error {
            RuntimeError::SecretDetected(found) => {
                result["reason"] = json!("secret_detected");
                result["detector"] = json!(found.detector);
                result["trigger"] = json!(found.trigger);
                result["masked"] = json!(found.masked);
                result["location"] = json!(found.location.as_deref().map(masked));
            }
            RuntimeError::NotFound(_) => result["reason"] = json!("not_found"),
            _ => result["reason"] = json!("invalid_input"),
        }
    }
    result
}
