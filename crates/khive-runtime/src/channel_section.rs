//! Opaque channel configuration and instance-bound component validation.

use std::collections::{btree_map::Entry, BTreeMap};
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::engine_config::ConfigError;
use crate::RuntimeError;

/// Values under `[channel]`, keyed by the component's exact registered name.
///
/// Unknown names are retained without effect. Only a registered component
/// interprets its value; a value alone never starts a component or installs a route.
///
/// `Debug` prints component names only: a value is the component's own
/// configuration and may hold credentials.
#[derive(Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct ChannelSectionConfig {
    values: BTreeMap<String, toml::Value>,
}

impl fmt::Debug for ChannelSectionConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChannelSectionConfig")
            .field("names", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ChannelSectionConfig {
    pub fn get(&self, name: &str) -> Option<&toml::Value> {
        self.values.get(name)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &toml::Value)> {
        self.values
            .iter()
            .map(|(name, value)| (name.as_str(), value))
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn insert(&mut self, name: String, value: toml::Value) -> Option<toml::Value> {
        self.values.insert(name, value)
    }

    /// Loading preserves every value; component validation happens at activation.
    pub fn validate(&self) -> Result<(), ConfigError> {
        Ok(())
    }
}

impl From<BTreeMap<String, toml::Value>> for ChannelSectionConfig {
    fn from(values: BTreeMap<String, toml::Value>) -> Self {
        Self { values }
    }
}

/// A component validates its own exact value, or its absence, before activation.
/// Checks must be pure and idempotent: host preparation and pack activation may
/// both invoke them. They must not start work or depend on exactly one invocation.
pub type ChannelConfigValidator =
    Arc<dyn Fn(Option<&toml::Value>) -> Result<(), RuntimeError> + Send + Sync>;

/// Validators supplied by the host before constructing its pack registry.
///
/// Clones retain the same callbacks. Independent registries share no mutable
/// registration state; callbacks must not start resident work during validation.
#[derive(Clone, Default)]
pub struct ChannelConfigValidators {
    validators: BTreeMap<String, (usize, ChannelConfigValidator)>,
}

impl fmt::Debug for ChannelConfigValidators {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChannelConfigValidators")
            .field("names", &self.validators.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ChannelConfigValidators {
    /// Register one component name without replacing an existing callback.
    pub fn register(
        &mut self,
        name: impl Into<String>,
        validator: ChannelConfigValidator,
    ) -> Result<(), RuntimeError> {
        let name = name.into();
        if name.is_empty() {
            return Err(RuntimeError::InvalidInput(
                "channel component name must not be empty".into(),
            ));
        }
        self.insert(name, validator)
    }

    fn insert(
        &mut self,
        name: String,
        validator: ChannelConfigValidator,
    ) -> Result<(), RuntimeError> {
        let order = self.validators.len();
        match self.validators.entry(name) {
            Entry::Vacant(entry) => {
                entry.insert((order, validator));
                Ok(())
            }
            Entry::Occupied(entry) => Err(RuntimeError::InvalidInput(format!(
                "channel component {:?} is already registered",
                entry.key()
            ))),
        }
    }

    /// Compose already validated registrations, preserving first-collision order.
    pub fn with_registrations(mut self, added: &Self) -> Result<Self, RuntimeError> {
        let mut callbacks: Vec<_> = added.validators.iter().collect();
        callbacks.sort_unstable_by_key(|(_, (order, _))| *order);
        for (name, (_, validator)) in callbacks {
            self.insert(name.clone(), validator.clone())?;
        }
        Ok(self)
    }

    /// Whether no component validator is registered.
    pub fn is_empty(&self) -> bool {
        self.validators.is_empty()
    }

    /// Validate registered components in name order, preserving their typed errors.
    /// Unregistered configuration remains retained and inert.
    pub fn validate(&self, section: &ChannelSectionConfig) -> Result<(), RuntimeError> {
        for (name, (_, validator)) in &self.validators {
            validator(section.get(name))?;
        }
        Ok(())
    }

    /// Run the validator registered for one component on its value; a
    /// component without a registered validator passes.
    pub fn validate_component(
        &self,
        name: &str,
        value: Option<&toml::Value>,
    ) -> Result<(), RuntimeError> {
        match self.validators.get(name) {
            Some((_, validator)) => validator(value),
            None => Ok(()),
        }
    }
}
