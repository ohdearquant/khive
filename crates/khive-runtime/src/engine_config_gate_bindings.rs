//! `[[gate.namespace_bindings]]` rows and `namespace_binding_mode` (ADR-007).

use khive_types::namespace::Namespace;
use serde::Deserialize;

use super::{ConfigError, GateSectionConfig};

/// One `[[gate.namespace_bindings]]` row: a namespace, named exactly, and the
/// actor ids that may read it and write it. Both lists are required.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NamespaceBindingRow {
    pub namespace: String,
    pub read: Vec<String>,
    pub write: Vec<String>,
}

impl GateSectionConfig {
    /// The binding table these keys configure; `Ok(None)` when there is none.
    pub fn namespace_binding_table(
        &self,
    ) -> Result<Option<khive_gate::NamespaceBindings>, khive_gate::NamespaceBindingError> {
        let rows = self
            .namespace_bindings
            .iter()
            .map(|row| khive_gate::NamespaceBinding {
                namespace: row.namespace.clone(),
                read: row.read.clone(),
                write: row.write.clone(),
            })
            .collect();
        khive_gate::NamespaceBindings::new(self.namespace_binding_mode, rows)
    }

    /// Refuse a table the gate cannot serve: a row naming `local`, two rows for
    /// one namespace, rows without a mode, a mode without rows, or a namespace
    /// or actor id that does not parse.
    pub(super) fn validate_namespace_bindings(&self) -> Result<(), ConfigError> {
        let invalid = |reason: String| ConfigError::InvalidNamespaceBindings { reason };
        self.namespace_binding_table()
            .map_err(|error| invalid(error.to_string()))?;
        for row in &self.namespace_bindings {
            Namespace::parse(&row.namespace)
                .map_err(|error| invalid(format!("namespace {:?}: {error}", row.namespace)))?;
            for id in row.read.iter().chain(&row.write) {
                Namespace::parse(id).map_err(|error| {
                    invalid(format!(
                        "the row for {:?} lists actor id {id:?}: {error}",
                        row.namespace
                    ))
                })?;
            }
        }
        Ok(())
    }

    /// Under `enforce`, refuse a configuration whose default read set (the
    /// actor's own id and `[actor] visible_namespaces`) holds a bound namespace
    /// whose `read` list leaves the actor out, naming the actor, the namespace
    /// and the access. Under `observe` the boot disclosure reports the same
    /// reads and the daemon starts.
    pub(super) fn validate_enforced_default_read_set(
        &self,
        actor_id: Option<&str>,
        visible_namespaces: &[String],
    ) -> Result<(), ConfigError> {
        let Ok(Some(table)) = self.namespace_binding_table() else {
            return Ok(());
        };
        if table.mode() != khive_gate::NamespaceBindingMode::Enforce {
            return Ok(());
        }
        let refusals: Vec<String> = table
            .default_read_set_refusals(actor_id, visible_namespaces)
            .into_iter()
            .map(|refusal| {
                format!(
                    "{} may not {} {:?}",
                    refusal.actor,
                    refusal.access.as_str(),
                    refusal.namespace
                )
            })
            .collect();
        if refusals.is_empty() {
            return Ok(());
        }
        Err(ConfigError::InvalidNamespaceBindings {
            reason: format!(
                "namespace_not_bound: the configured default read set reaches a bound namespace: {}",
                refusals.join("; ")
            ),
        })
    }
}
