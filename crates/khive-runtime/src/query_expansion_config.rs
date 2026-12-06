//! Explicit operator limits and generator identity for ADR-160 D9.
//!
//! Absence of this policy disables expansion. Deserializing a present policy validates every
//! required field before the infallible runtime configuration conversion can run. Struct fields
//! are declared in lexical key order so serialization of the effective policy is stable.

use khive_retrieval::query_variants::QueryVariantLimits;
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{RuntimeError, RuntimeResult};

/// An explicitly enabled query-expansion policy. There are no implicit enabled limits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct QueryExpansionPolicy {
    pub generator: QueryExpanderIdentity,
    /// Keep the complete limits off the stack of configuration/boot callers.
    /// Serde preserves the same nested limits object.
    pub limits: Box<ExpansionLimits>,
}

impl QueryExpansionPolicy {
    /// Check the complete generator identity and all immutable v1 ceilings.
    pub fn validate(&self) -> RuntimeResult<()> {
        self.generator.validate()?;
        self.limits.validate()
    }

    /// Validated limits passed to the pure query-variant implementation.
    pub fn variant_limits(&self) -> RuntimeResult<QueryVariantLimits> {
        self.validate()?;
        self.limits.variant_limits()
    }
}

impl<'de> Deserialize<'de> for QueryExpansionPolicy {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Policy {
            generator: QueryExpanderIdentity,
            limits: Box<ExpansionLimits>,
        }
        let policy = Policy::deserialize(deserializer)?;
        let policy = Self {
            generator: policy.generator,
            limits: policy.limits,
        };
        policy.validate().map_err(serde::de::Error::custom)?;
        Ok(policy)
    }
}

/// Provider-owned immutable identity; strings are checked exactly, never trimmed or folded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryExpanderIdentity {
    pub id: String,
    pub identity_fingerprint: String,
    pub revision: String,
}

impl QueryExpanderIdentity {
    /// Check the registry key, governed revision and lowercase SHA-256 spelling.
    pub fn validate(&self) -> RuntimeResult<()> {
        if self.id.is_empty()
            || self.id.len() > 64
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(invalid(
                "generator.id must be 1..=64 bytes from [A-Za-z0-9._-]",
            ));
        }
        if self.revision.is_empty()
            || self.revision.len() > 128
            || !self.revision.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(invalid(
                "generator.revision must be 1..=128 ASCII graphic bytes",
            ));
        }
        if self.identity_fingerprint.len() != 64
            || !self
                .identity_fingerprint
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid(
                "generator.identity_fingerprint must be exactly 64 lowercase hexadecimal bytes",
            ));
        }
        Ok(())
    }
}

/// Explicit effective work, output and cache bounds. Zero disables only the entire cache.
///
/// Direct Rust constructors must call `validate`; deserialization of `QueryExpansionPolicy`
/// does so automatically. No duration, count or size is inferred from another limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpansionLimits {
    pub cache_bytes: usize,
    pub cache_entries: usize,
    pub cache_ttl_seconds: u64,
    pub child_deadline_ms: u64,
    pub extra_ann_calls: usize,
    pub extra_ann_raw_candidates: usize,
    pub extra_embedding_calls: usize,
    pub extra_fts_calls: usize,
    pub extra_fts_rows: usize,
    pub extra_namespace_backend_calls: usize,
    pub extra_row_hydrations: usize,
    pub max_fused_candidates: usize,
    pub max_generated_bytes: usize,
    pub max_generated_variants: usize,
    pub max_inflight: usize,
    pub max_output_tokens: usize,
    pub max_variant_bytes: usize,
    pub return_reserve_ms: u64,
}

impl ExpansionLimits {
    /// Validate every effective limit, including the all-or-none cache configuration.
    pub fn validate(&self) -> RuntimeResult<()> {
        for (name, value, ceiling) in [
            ("child_deadline_ms", self.child_deadline_ms, 10_000),
            ("return_reserve_ms", self.return_reserve_ms, 1_000),
        ] {
            if value == 0 || value > ceiling {
                return Err(invalid(&format!("limits.{name} must be in 1..={ceiling}")));
            }
        }
        for (name, value, ceiling) in [
            ("max_inflight", self.max_inflight, 4),
            ("extra_fts_calls", self.extra_fts_calls, 3),
            ("extra_fts_rows", self.extra_fts_rows, 768),
            ("extra_embedding_calls", self.extra_embedding_calls, 4),
            ("extra_ann_calls", self.extra_ann_calls, 12),
            (
                "extra_ann_raw_candidates",
                self.extra_ann_raw_candidates,
                1_536,
            ),
            ("extra_row_hydrations", self.extra_row_hydrations, 1_536),
            (
                "extra_namespace_backend_calls",
                self.extra_namespace_backend_calls,
                192,
            ),
            ("max_fused_candidates", self.max_fused_candidates, 127),
            ("max_generated_variants", self.max_generated_variants, 3),
            ("max_variant_bytes", self.max_variant_bytes, 256),
            ("max_generated_bytes", self.max_generated_bytes, 1_024),
            ("max_output_tokens", self.max_output_tokens, 192),
        ] {
            if value == 0 || value > ceiling {
                return Err(invalid(&format!("limits.{name} must be in 1..={ceiling}")));
            }
        }
        for (name, value, ceiling) in [
            ("cache_bytes", self.cache_bytes, 67_108_864),
            ("cache_entries", self.cache_entries, 4_096),
        ] {
            if value > ceiling {
                return Err(invalid(&format!("limits.{name} must be in 0..={ceiling}")));
            }
        }
        if self.cache_ttl_seconds > 86_400 {
            return Err(invalid("limits.cache_ttl_seconds must be in 0..=86400"));
        }
        let disabled =
            self.cache_bytes == 0 && self.cache_entries == 0 && self.cache_ttl_seconds == 0;
        let enabled = self.cache_bytes > 0 && self.cache_entries > 0 && self.cache_ttl_seconds > 0;
        if !disabled && !enabled {
            return Err(invalid("limits cache_bytes, cache_entries and cache_ttl_seconds must be all zero or all positive"));
        }
        Ok(())
    }

    /// Produce the existing pure helper's validated limits without lowering operator values.
    pub fn variant_limits(&self) -> RuntimeResult<QueryVariantLimits> {
        self.validate()?;
        QueryVariantLimits::try_new(
            self.max_generated_variants,
            self.max_variant_bytes,
            self.max_generated_bytes,
            self.max_output_tokens,
            self.max_fused_candidates,
        )
        .map_err(|error| invalid(&error.to_string()))
    }
}

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::InvalidInput(format!("query_expansion.{message}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_config::KhiveConfig;
    use serde_json::{json, Value};

    // Independent transcription of D9's ceilings; each field must survive the actual loader.
    const LIMITS: [(&str, u64, bool); 18] = [
        ("cache_bytes", 67_108_864, true),
        ("cache_entries", 4_096, true),
        ("cache_ttl_seconds", 86_400, true),
        ("child_deadline_ms", 10_000, false),
        ("extra_ann_calls", 12, false),
        ("extra_ann_raw_candidates", 1_536, false),
        ("extra_embedding_calls", 4, false),
        ("extra_fts_calls", 3, false),
        ("extra_fts_rows", 768, false),
        ("extra_namespace_backend_calls", 192, false),
        ("extra_row_hydrations", 1_536, false),
        ("max_fused_candidates", 127, false),
        ("max_generated_bytes", 1_024, false),
        ("max_generated_variants", 3, false),
        ("max_inflight", 4, false),
        ("max_output_tokens", 192, false),
        ("max_variant_bytes", 256, false),
        ("return_reserve_ms", 1_000, false),
    ];

    fn policy_value() -> Value {
        let limits: serde_json::Map<_, _> = LIMITS
            .iter()
            .map(|(key, ceiling, _)| ((*key).to_owned(), json!(ceiling)))
            .collect();
        json!({"generator": {
            "id": "Provider_1.test-2", "revision": "revision:1",
            "identity_fingerprint": "0123456789abcdef".repeat(4)
        }, "limits": limits})
    }

    fn load_document(document: &Value) -> Result<KhiveConfig, crate::engine_config::ConfigError> {
        load_text(&toml::to_string(document).unwrap())
    }

    fn load_text(text: &str) -> Result<KhiveConfig, crate::engine_config::ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("khive.toml");
        std::fs::write(&file, text).unwrap();
        KhiveConfig::load(Some(&file)).map(|value| value.expect("explicit config exists"))
    }

    #[test]
    fn absent_policy_stays_disabled_and_both_runtime_mapping_branches_keep_exact_policy() {
        assert!(load_text("").unwrap().query_expansion.is_none());
        assert!(crate::RuntimeConfig::no_embeddings()
            .query_expansion
            .is_none());
        for engines_declared in [false, true] {
            for enabled in [false, true] {
                let mut document = json!({});
                if enabled {
                    document["query_expansion"] = policy_value();
                }
                let mut config = load_document(&document).unwrap();
                config.engines_declared = engines_declared;
                let expected = config.query_expansion.clone();
                // A loaded absent policy must not inherit a programmatic enabled base.
                let base = crate::RuntimeConfig {
                    query_expansion: Some(serde_json::from_value(policy_value()).unwrap()),
                    ..crate::RuntimeConfig::no_embeddings()
                };
                let mapped = crate::config::runtime_config_from_khive_config(&config, base);
                assert_eq!(mapped.query_expansion, expected);
            }
        }
    }

    #[test]
    fn startup_rejects_every_missing_zero_negative_and_above_ceiling_limit() {
        for (field, ceiling, cache) in LIMITS {
            let mut missing = policy_value();
            missing["limits"].as_object_mut().unwrap().remove(field);
            assert!(
                load_document(&json!({"query_expansion": missing})).is_err(),
                "missing {field}"
            );
            let mut values = vec![json!(-1), json!(ceiling + 1)];
            if !cache {
                values.push(json!(0));
            }
            for value in values {
                let mut policy = policy_value();
                policy["limits"][field] = value.clone();
                let error = load_document(&json!({"query_expansion": policy})).unwrap_err();
                assert!(
                    error.to_string().contains(field),
                    "{field}={value}: {error}"
                );
            }
        }
    }

    #[test]
    fn startup_rejects_integer_overflow_without_truncating_any_limit() {
        for (field, ceiling, _) in LIMITS {
            let mut policy = policy_value();
            // A string sentinel lets this fixture spell integers beyond JSON/TOML's ranges.
            policy["limits"][field] = json!("OVERFLOW");
            let document = json!({"query_expansion": policy});
            let json_text = serde_json::to_string(&document)
                .unwrap()
                .replace("\"OVERFLOW\"", "18446744073709551616");
            assert!(
                serde_json::from_str::<KhiveConfig>(&json_text).is_err(),
                "{field}"
            );
            let toml_text = toml::to_string(&document)
                .unwrap()
                .replace("\"OVERFLOW\"", "18446744073709551616");
            assert!(load_text(&toml_text).is_err(), "{field}");
            let mut policy = policy_value();
            policy["limits"][field] = json!(ceiling);
            assert!(
                load_document(&json!({"query_expansion": policy})).is_ok(),
                "{field}"
            );
        }
    }

    #[test]
    fn cache_is_all_zero_or_all_positive_and_pure_limits_keep_every_lowered_value() {
        for mask in 0..8 {
            let mut policy = policy_value();
            for (bit, key) in ["cache_bytes", "cache_entries", "cache_ttl_seconds"]
                .iter()
                .enumerate()
            {
                policy["limits"][key] = json!(usize::from(mask & (1 << bit) != 0));
            }
            assert_eq!(
                load_document(&json!({"query_expansion": policy})).is_ok(),
                mask == 0 || mask == 7,
                "cache mask {mask}"
            );
        }
        let mut policy = policy_value();
        for (field, _, cache) in LIMITS {
            policy["limits"][field] = json!(if cache { 0 } else { 1 });
        }
        let policy = load_document(&json!({"query_expansion": policy}))
            .unwrap()
            .query_expansion
            .unwrap();
        let pure = policy.variant_limits().unwrap();
        assert_eq!(
            (
                pure.max_generated_variants(),
                pure.max_variant_bytes(),
                pure.max_generated_bytes(),
                pure.max_output_tokens(),
                pure.max_fused_candidates()
            ),
            (1, 1, 1, 1, 1)
        );
        let mut invalid_policy = policy;
        invalid_policy.limits.extra_fts_rows = 0;
        assert!(invalid_policy.limits.variant_limits().is_err());
        let config = KhiveConfig {
            query_expansion: Some(invalid_policy),
            ..KhiveConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn startup_identity_is_exact_ascii_and_lowercase_digest_with_no_implicit_parts() {
        for (key, invalid_values) in [
            (
                "id",
                vec![
                    String::new(),
                    "a".repeat(65),
                    " bad".into(),
                    "x/y".into(),
                    "é".into(),
                ],
            ),
            (
                "revision",
                vec![
                    String::new(),
                    "a".repeat(129),
                    "x y".into(),
                    "x\n".into(),
                    "\u{7f}".into(),
                    "é".into(),
                ],
            ),
            (
                "identity_fingerprint",
                vec![
                    "a".repeat(63),
                    "a".repeat(65),
                    "A".repeat(64),
                    "g".repeat(64),
                    "é".repeat(32),
                ],
            ),
        ] {
            for invalid_value in invalid_values {
                let mut policy = policy_value();
                policy["generator"][key] = json!(invalid_value);
                let error = load_document(&json!({"query_expansion": policy})).unwrap_err();
                assert!(error.to_string().contains(key), "{error}");
            }
            let mut missing = policy_value();
            missing["generator"].as_object_mut().unwrap().remove(key);
            assert!(load_document(&json!({"query_expansion": missing})).is_err());
        }
        let mut boundary = policy_value();
        boundary["generator"]["id"] = json!("Z".repeat(64));
        boundary["generator"]["revision"] = json!("~".repeat(128));
        assert!(load_document(&json!({"query_expansion": boundary})).is_ok());
        for path in [vec![], vec!["generator"], vec!["limits"]] {
            let mut policy = policy_value();
            let mut target = &mut policy;
            for key in path {
                target = &mut target[key];
            }
            target["misspelled"] = json!(1);
            assert!(load_document(&json!({"query_expansion": policy})).is_err());
        }
        for key in ["generator", "limits"] {
            let mut policy = policy_value();
            policy.as_object_mut().unwrap().remove(key);
            assert!(load_document(&json!({"query_expansion": policy})).is_err());
        }
    }

    #[test]
    fn policy_limits_stay_indirect_with_the_same_serialized_shape() {
        // Boot futures carry the policy even when expansion is disabled. Keep
        // its inline representation to the identity plus pointer/alignment.
        assert!(
            std::mem::size_of::<QueryExpansionPolicy>()
                <= std::mem::size_of::<QueryExpanderIdentity>() + 2 * std::mem::size_of::<usize>()
        );
        #[derive(Serialize)]
        struct InlinePolicy<'a> {
            generator: &'a QueryExpanderIdentity,
            limits: &'a ExpansionLimits,
        }
        let expected = policy_value();
        let policy: QueryExpansionPolicy = serde_json::from_value(expected.clone()).unwrap();
        let inline = InlinePolicy {
            generator: &policy.generator,
            limits: &policy.limits,
        };
        assert_eq!(
            serde_json::to_vec(&policy).unwrap(),
            serde_json::to_vec(&inline).unwrap()
        );
        assert_eq!(serde_json::to_value(&policy).unwrap(), expected);
        // MCP includes this enabled tag in the effective policy fingerprint.
        assert_eq!(
            serde_json::to_vec(&(true, &policy)).unwrap(),
            serde_json::to_vec(&(true, &inline)).unwrap()
        );
    }

    #[test]
    fn effective_policy_serializes_in_sorted_key_order_independent_of_input_order() {
        let expected = policy_value();
        let policy: QueryExpansionPolicy = serde_json::from_value(expected.clone()).unwrap();
        let bytes = serde_json::to_string(&policy).unwrap();
        // The independently assembled BTreeMap pins sorted output, including both nested objects.
        fn sorted(value: &Value) -> String {
            match value {
                Value::Object(map) => {
                    let ordered: std::collections::BTreeMap<_, _> = map.iter().collect();
                    format!(
                        "{{{}}}",
                        ordered
                            .into_iter()
                            .map(|(k, v)| format!(
                                "{}:{}",
                                serde_json::to_string(k).unwrap(),
                                sorted(v)
                            ))
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                }
                _ => serde_json::to_string(value).unwrap(),
            }
        }
        assert_eq!(bytes, sorted(&expected));
        let reversed_limits = LIMITS
            .iter()
            .rev()
            .map(|(k, v, _)| format!("{k}={v}\n"))
            .collect::<String>();
        let text = format!("[query_expansion.limits]\n{reversed_limits}[query_expansion.generator]\nrevision=\"revision:1\"\nidentity_fingerprint=\"{}\"\nid=\"Provider_1.test-2\"\n", "0123456789abcdef".repeat(4));
        let loaded = load_text(&text).unwrap().query_expansion.unwrap();
        assert_eq!(serde_json::to_string(&loaded).unwrap(), bytes);
    }
}
