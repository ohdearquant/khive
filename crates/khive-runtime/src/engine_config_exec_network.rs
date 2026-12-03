//! `[exec.network]` (ADR-181 Amendments 13 and 14): the host setting for
//! registrations that declare `network`, and its validation.

use serde::Deserialize;

use super::ConfigError;

/// `[exec.network]` (ADR-181 Amendments 13 and 14): the host setting for
/// registrations that declare `network`, and the macOS builds the outbound
/// profile was measured on. `enabled` is off whenever it is absent, the
/// table is absent or no file was read.
///
/// ```toml
/// [exec.network]
/// enabled = true
/// os_builds = ["26B118"]
/// ```
#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExecNetworkConfig {
    #[serde(default, deserialize_with = "network_enabled")]
    pub enabled: bool,
    /// macOS build identifiers (`sysctl kern.osversion`), each two digits,
    /// one uppercase letter, one to four digits and an optional lowercase
    /// letter.
    #[serde(default)]
    pub os_builds: Vec<String>,
}

impl ExecNetworkConfig {
    /// ADR-181 Amendment 14 item 3: the build list is checked whether or
    /// not the setting is on, and the setting cannot be on without one.
    pub(super) fn validate(&self) -> Result<(), ConfigError> {
        for build in &self.os_builds {
            if !is_macos_build(build) {
                return Err(ConfigError::InvalidExecConfig {
                    key: "network.os_builds".to_string(),
                    reason: format!(
                        "{build:?} is not a macOS build identifier: two digits, one uppercase letter, one to four digits and an optional lowercase letter"
                    ),
                });
            }
        }
        if self.enabled && self.os_builds.is_empty() {
            return Err(ConfigError::InvalidExecConfig {
                key: "network.os_builds".to_string(),
                reason: "enabled = true needs at least one macOS build the outbound profile was measured on".to_string(),
            });
        }
        Ok(())
    }
}

/// `enabled` takes a boolean and nothing else, a string `"true"` included,
/// and the refusal names the key.
fn network_enabled<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    <bool as Deserialize>::deserialize(deserializer).map_err(|error| {
        <D::Error as serde::de::Error>::custom(format!(
            "[exec.network] enabled must be a boolean: {error}"
        ))
    })
}

/// Whether `build` has the form of a macOS build identifier: two digits, one
/// uppercase letter, one to four digits and an optional lowercase letter.
pub fn is_macos_build(build: &str) -> bool {
    let bytes = build.as_bytes();
    let digits = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    if bytes.len() < 4 || digits(0) != 2 || !bytes[2].is_ascii_uppercase() {
        return false;
    }
    let following = digits(3);
    if !(1..=4).contains(&following) {
        return false;
    }
    match &bytes[3 + following..] {
        [] => true,
        [suffix] => suffix.is_ascii_lowercase(),
        _ => false,
    }
}
