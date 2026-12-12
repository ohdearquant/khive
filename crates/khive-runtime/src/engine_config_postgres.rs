//! `[postgres.<backend>]` settings for a backend with `kind = "postgres"` (ADR-228).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Deserialize;

use super::{BackendConfig, BackendKind, ConfigError};

/// Settings for one Postgres backend, keyed by its `[[backends]]` name.
///
/// ```toml
/// [[backends]]
/// name = "main"
/// kind = "postgres"
/// read_only = true
///
/// [postgres.main]
/// url_env = "KHIVE_POSTGRES_URL"
/// schema = "khive"
/// root_cert_path = "/etc/khive/ca.pem" # optional custom CA bundle for verify-full
/// ```
///
/// The database URL is read from the named environment variable when the
/// backend opens. The config file never holds the URL, so it never holds a
/// password; the read-only flag is the backend's own `read_only`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PostgresBackendSettings {
    /// Name of the environment variable that holds the database URL.
    /// Required; an empty name is refused at validation.
    #[serde(default)]
    pub url_env: String,
    /// Schema that qualifies every table, index, sequence and trigger.
    /// Required; an empty name is refused at validation.
    #[serde(default)]
    pub schema: String,
    /// Optional path to a PEM file of trusted root certificates for
    /// `sslmode=verify-full`. When set, only those roots are trusted and the
    /// bundled public web roots are not loaded. When unset, the bundled public
    /// web roots are used.
    #[serde(default)]
    pub root_cert_path: Option<PathBuf>,
    /// A `url` key written in the file. Its value is dropped unread, so the
    /// refusal that follows quotes nothing of it; an unknown-field error from
    /// the TOML parser would print the whole line, password included.
    #[serde(default, rename = "url")]
    url_in_file: Option<DroppedValue>,
}

/// A config value consumed without being kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DroppedValue;

impl<'de> Deserialize<'de> for DroppedValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(deserializer)?;
        Ok(Self)
    }
}

/// Check every Postgres backend and its settings.
///
/// Runs before the SQLite-specific backend checks so a Postgres entry is
/// never judged by SQLite rules. A build without the `postgres` feature opens
/// no Postgres store, so there a declaration that passes every check is still
/// refused, with the name of the first Postgres backend.
pub(super) fn validate_postgres_backends(
    backends: &[BackendConfig],
    settings: &BTreeMap<String, PostgresBackendSettings>,
) -> Result<(), ConfigError> {
    if let Some(name) = settings.keys().find(|name| {
        !backends
            .iter()
            .any(|backend| &backend.name == *name && backend.kind == BackendKind::Postgres)
    }) {
        return Err(ConfigError::InvalidPostgresConfig {
            name: name.clone(),
            reason: "[postgres.<name>] names no [[backends]] entry with kind = \"postgres\""
                .to_owned(),
        });
    }
    let mut first = None;
    for backend in backends
        .iter()
        .filter(|backend| backend.kind == BackendKind::Postgres)
    {
        validate_postgres_backend(backend, settings)?;
        first.get_or_insert(backend);
    }
    match first {
        Some(backend) if !cfg!(feature = "postgres") => {
            Err(ConfigError::PostgresBackendNotServed {
                name: backend.name.clone(),
            })
        }
        _ => Ok(()),
    }
}

/// Check one Postgres backend and its `[postgres.<name>]` settings.
fn validate_postgres_backend(
    backend: &BackendConfig,
    settings: &BTreeMap<String, PostgresBackendSettings>,
) -> Result<(), ConfigError> {
    let invalid = |reason: String| ConfigError::InvalidPostgresConfig {
        name: backend.name.clone(),
        reason,
    };
    if let Some(field) = sqlite_only_field(backend) {
        return Err(invalid(format!(
            "field `{field}` applies to SQLite backends only"
        )));
    }
    let entry = settings.get(&backend.name).ok_or_else(|| {
        invalid("no [postgres.<name>] table gives its url_env and schema".to_owned())
    })?;
    if entry.url_in_file.is_some() {
        return Err(invalid(
            "a database URL is never written in the config file; put it in an environment \
             variable and name that variable in url_env"
                .to_owned(),
        ));
    }
    if !is_environment_variable_name(&entry.url_env) {
        return Err(invalid(
            "url_env is an environment variable name: ASCII letters, digits and \
             underscores, not starting with a digit"
                .to_owned(),
        ));
    }
    khive_storage::validate_postgres_schema_name(&entry.schema)
        .map_err(|error| invalid(format!("schema: {error}")))?;
    if let Some(path) = &entry.root_cert_path {
        if path.as_os_str().is_empty() {
            return Err(invalid("root_cert_path is not empty".to_owned()));
        }
    }
    Ok(())
}

#[cfg(feature = "postgres")]
impl PostgresBackendSettings {
    /// The project `backend` names: the database URL read now from the variable
    /// `url_env` names, the schema, and the access its `read_only` gives.
    pub fn project(&self, backend: &BackendConfig) -> Result<crate::PostgresProject, ConfigError> {
        self.project_from(backend, |name| std::env::var(name).ok())
    }

    /// [`Self::project`] with the environment read through `lookup`. A refusal
    /// names the variable and never quotes its value.
    pub(crate) fn project_from(
        &self,
        backend: &BackendConfig,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<crate::PostgresProject, ConfigError> {
        let invalid = |reason: String| ConfigError::InvalidPostgresConfig {
            name: backend.name.clone(),
            reason,
        };
        let text = lookup(&self.url_env).ok_or_else(|| {
            invalid(format!(
                "the environment variable {} that url_env names is not set",
                self.url_env
            ))
        })?;
        let url = khive_storage::PostgresUrl::parse(&text)
            .map_err(|error| invalid(format!("the URL in {}: {error}", self.url_env)))?;
        let access = if backend.read_only {
            crate::PostgresOpenMode::ReadOnly
        } else {
            crate::PostgresOpenMode::ReadWrite
        };
        Ok(
            crate::PostgresProject::new(url, self.schema.clone(), access)
                .with_root_cert_path(self.root_cert_path.clone()),
        )
    }
}

/// The first `[[backends]]` field set on a Postgres backend that only a SQLite
/// backend reads.
fn sqlite_only_field(backend: &BackendConfig) -> Option<&'static str> {
    [
        ("path", backend.path.is_some()),
        ("cache_mb", backend.cache_mb.is_some()),
        ("journal_mode", backend.journal_mode.is_some()),
        ("wal_ceiling_bytes", backend.wal_ceiling_bytes.is_some()),
        ("disk_reserve_bytes", backend.disk_reserve_bytes.is_some()),
        (
            "disk_guard_deadline_ms",
            backend.disk_guard_deadline_ms.is_some(),
        ),
    ]
    .into_iter()
    .find_map(|(field, set)| set.then_some(field))
}

fn is_environment_variable_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}
