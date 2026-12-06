//! File loading with preserved public-write policy provenance.

use std::path::{Path, PathBuf};

use super::{
    canonical_engine_name, embed_batch, git_public_write, peers, ConfigError, KhiveConfig,
    SchemaSyntaxProbe,
};

impl KhiveConfig {
    /// Load and validate a `KhiveConfig` from an explicit path.
    ///
    /// Search order:
    /// 1. `path` argument (explicit override — e.g. from `--config` / `KHIVE_CONFIG`)
    /// 2. `./.khive/config.toml` (project-local config, relative to the MCP server cwd)
    ///
    /// The project-local default collocates config with the `khive-test.db` that already
    /// lives under `.khive/` in each project directory. `~/.khive/config.toml` is searched
    /// by [`KhiveConfig::load_with_home_fallback`] when the project-local file is absent.
    ///
    /// If the resolved file does **not exist**, returns `Ok(None)`.
    /// A missing config is not an error — callers fall back to the env-var path.
    ///
    /// If the file exists but cannot be parsed, returns a `ConfigError`.
    /// After parsing, `validate()` runs and any logical errors are returned.
    /// A supplied path is an explicit host selection. Retained automatically
    /// discovered paths must use [`Self::load_discovered`] instead.
    pub fn load(path: Option<&Path>) -> Result<Option<Self>, ConfigError> {
        match path {
            Some(path) => Self::load_selected(path, true),
            None => Self::load_discovered(Path::new(".khive/config.toml")),
        }
    }

    /// Load an automatically discovered file without granting host policy authority.
    ///
    /// Callers retaining a selected path for a later load must retain its origin:
    /// an automatic selection remains discovered even when its path is now known.
    /// A nonempty public-write rule list requires explicit host selection instead.
    pub fn load_discovered(path: &Path) -> Result<Option<Self>, ConfigError> {
        Self::load_selected(path, false)
    }

    /// Reload one fixed discovered path without promoting it to host authority.
    ///
    /// This preserves provenance when a host forwards its selected discovery
    /// result to another process. A missing selected file fails without fallback.
    pub fn load_discovered_with_source(
        path: &Path,
    ) -> Result<Option<(Self, PathBuf)>, ConfigError> {
        if !path.exists() {
            return Err(ConfigError::ExplicitConfigMissing {
                path: path.to_path_buf(),
            });
        }
        let config =
            Self::load_discovered(path)?.ok_or_else(|| ConfigError::ExplicitConfigMissing {
                path: path.to_path_buf(),
            })?;
        Ok(Some((config, Self::diagnostic_config_path(path))))
    }

    fn load_selected(resolved: &Path, trusted: bool) -> Result<Option<Self>, ConfigError> {
        if !resolved.exists() {
            return Ok(None);
        }

        // Diagnostics name the canonical path so an error is actionable from
        // any cwd; resolution keeps using `resolved` as given.
        let diagnostic_path =
            std::fs::canonicalize(resolved).unwrap_or_else(|_| resolved.to_path_buf());
        let raw = std::fs::read_to_string(resolved)
            .map_err(|source| ConfigError::from(source).in_file(&diagnostic_path))?;
        let mut document: toml::Value =
            toml::from_str(&raw).map_err(|source| ConfigError::Parse {
                path: diagnostic_path.clone(),
                source: git_public_write::safe_parse_error(&raw, &source),
            })?;
        // Read rules separately so malformed fields never retain their values in a
        // parser error. The rest of the detached document contains no rule literals.
        let (public_write_rules, had_rules) = git_public_write::take_rules(&mut document)
            .map_err(|error| error.in_file(&diagnostic_path))?;
        if !trusted && !public_write_rules.is_empty() {
            return Err(git_public_write::untrusted().in_file(&diagnostic_path));
        }
        let schema_probe: SchemaSyntaxProbe =
            toml::from_str(&raw).map_err(|source| ConfigError::SchemaParse {
                path: diagnostic_path.clone(),
                key: if document
                    .get("schema")
                    .is_some_and(|value| !value.is_table())
                {
                    "schema"
                } else {
                    "schema.strict"
                },
                source: Box::new(if had_rules {
                    git_public_write::safe_parse_error(&raw, &source)
                } else {
                    source
                }),
            })?;
        let unknown_schema_keys: Vec<String> = document
            .get("schema")
            .and_then(toml::Value::as_table)
            .map(|table| {
                table
                    .keys()
                    .filter(|key| key.as_str() != "strict")
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let (embed, unknown_embed_keys) = embed_batch::parse(&raw, &document, &diagnostic_path)
            .map_err(|error| git_public_write::safe_policy_error(error, &raw, had_rules))?;
        let engines_declared = peers::normalize_engine_input(&mut document, &diagnostic_path)
            .map_err(|error| error.in_file(&diagnostic_path))?;
        // Keep the validated original-order embed parse. Detached TOML tables
        // can reorder unknown keys into the reserved datetime-marker position.
        if let Some(table) = document.as_table_mut() {
            table.remove("embed");
        }
        let mut cfg: KhiveConfig = document.try_into().map_err(|source| ConfigError::Parse {
            path: diagnostic_path.clone(),
            source,
        })?;
        cfg.git_write.public_write_rules = public_write_rules;
        cfg.schema = schema_probe.schema;
        cfg.embed = embed;
        cfg.engines_declared = engines_declared;
        crate::credentials::read_tables(&raw, &mut cfg)
            .map_err(|error| ConfigError::from(error).in_file(&diagnostic_path))?;
        cfg.validate()
            .map_err(|error| error.in_file(&diagnostic_path))?;
        for engine in &mut cfg.engines {
            engine.name = canonical_engine_name(&engine.name);
        }
        for key in unknown_schema_keys {
            tracing::warn!(target: "khive.config.schema",
                key = %crate::secret_gate::bounded_masked_log_text(&key),
                file = %crate::secret_gate::bounded_masked_log_text(&diagnostic_path.to_string_lossy()),
                "ignoring unknown schema configuration key");
        }
        for key in unknown_embed_keys {
            tracing::warn!(target: "khive.config.embed",
                key = %crate::secret_gate::bounded_masked_log_text(&key),
                file = %crate::secret_gate::bounded_masked_log_text(&diagnostic_path.to_string_lossy()),
                "ignoring unknown embed configuration key");
        }
        Ok(Some(cfg))
    }
}
