//! Bounded, screened ADR-021 Delta 4 reads. No public verb or write authority.

use khive_storage::StorageError;
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{opaque_cursor, KhiveRuntime, NamespaceToken, RuntimeError};

mod state;
mod walk;
use state::State;

const PURPOSE: &[u8] = b"khive.memory.supersede-census.v1";
const VERSION: u8 = 1;
const PAGE_BUDGET: usize = 1000;

/// A namespace already screened against the current resolved readable set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CensusNamespace {
    Readable(String),
    Unreadable,
}

/// Readable source evidence; expanded target IDs never leave the Runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryCensusFinding {
    Property {
        carrier_id: Uuid,
        carrier_namespace: String,
        stored_value: String,
        target_namespace: CensusNamespace,
    },
    /// An edge routed to another backend; no endpoint evidence is read here.
    RemoteTarget {
        edge_id: Uuid,
        edge_namespace: String,
    },
    /// No local primary endpoint exists at the target ID.
    LocalDangling {
        edge_id: Uuid,
        edge_namespace: String,
    },
    Edge {
        edge_id: Uuid,
        edge_namespace: String,
        source_namespace: CensusNamespace,
        target_namespace: CensusNamespace,
    },
}

/// A page can have no findings and still require its encrypted continuation.
#[derive(Debug)]
pub struct MemoryCensusPage {
    pub findings: Vec<MemoryCensusFinding>,
    /// Conservative charged work, including misses, rechecks and prefetch.
    pub examined: usize,
    pub next: Option<String>,
}

/// Refusals contain no private cursor, endpoint ID, or hidden namespace.
#[derive(Debug, thiserror::Error)]
pub enum MemoryCensusError {
    #[error("memory census cursor unavailable; restart the census without a cursor")]
    CursorUnavailable,
    #[error("memory census carrier changed; restart the census without a cursor")]
    CarrierChanged,
    #[error("memory census edge changed; restart the census without a cursor")]
    EdgeChanged,
    #[error("memory census encountered an invalid stored row")]
    MalformedRow,
    #[error(transparent)]
    Read(#[from] RuntimeError),
}

impl From<StorageError> for MemoryCensusError {
    fn from(error: StorageError) -> Self {
        Self::Read(error.into())
    }
}

/// Binds a census to one actual Runtime/backend and the caller's resolved read
/// set. Default visibility and ownership grants never widen this set.
///
/// This is an internal consumer capability, not a Gate bypass: the calling pack
/// must obtain its token through ordinary admitted dispatch. It starts no store
/// factories, schema preparation, audit, recall telemetry or maintenance.
///
/// ```compile_fail
/// use khive_runtime::MemoryCensusScope;
/// fn expose(scope: &MemoryCensusScope<'_>) { println!("{scope:?}"); }
/// ```
pub struct MemoryCensusScope<'a> {
    runtime: &'a KhiveRuntime,
    namespaces: Vec<String>,
    fingerprint: [u8; 32],
}

impl<'a> MemoryCensusScope<'a> {
    pub fn new(runtime: &'a KhiveRuntime, token: &NamespaceToken) -> Self {
        let mut namespaces: Vec<_> = token
            .visible_namespaces()
            .iter()
            .map(|namespace| namespace.as_str().to_owned())
            .collect();
        namespaces.sort();
        namespaces.dedup();
        let binding = json!({
            "runtime": runtime.neighbor_cursor_domain,
            "backend": runtime.backend_id().as_str(),
            "actor": token.actor(),
            "verified_actor": token.verified_actor(),
            "namespace": token.namespace().as_str(),
            "read_namespaces": namespaces,
        });
        Self {
            runtime,
            namespaces,
            fingerprint: Sha256::digest(binding.to_string().as_bytes()).into(),
        }
    }

    /// Read at most 1,000 charged rows/probes, globally ordered by readable
    /// source ID, then namespace and population. Prefix targets finish before
    /// another source can advance. Resume revalidates the live carrier before
    /// using its encrypted inner boundary. Errors discard the whole page.
    ///
    /// Remote and locally dangling edges are separate source-only findings.
    /// A remote UUID is never interpreted against the local store.
    pub async fn page(&self, after: Option<&str>) -> Result<MemoryCensusPage, MemoryCensusError> {
        self.read_page(after, PAGE_BUDGET).await
    }

    fn screen(&self, namespace: &str) -> CensusNamespace {
        if self.namespaces.iter().any(|readable| readable == namespace) {
            CensusNamespace::Readable(namespace.to_owned())
        } else {
            CensusNamespace::Unreadable
        }
    }

    fn envelope_limit(&self) -> Result<usize, MemoryCensusError> {
        // Each namespace has two fixed-size source heads; only honored UUID
        // strings/prefixes (at most 45 bytes) survive source-row decoding.
        self.namespaces
            .len()
            .checked_mul(1024)
            .and_then(|size| size.checked_add(2048))
            .ok_or(MemoryCensusError::CursorUnavailable)
    }

    fn open_state(&self, encoded: &str) -> Result<State, MemoryCensusError> {
        let max_length = self.envelope_limit()?;
        let bytes = opaque_cursor::process_codec()
            .and_then(|codec| {
                codec.open_bytes(VERSION, PURPOSE, &self.fingerprint, encoded, 1..=max_length)
            })
            .map_err(|_| MemoryCensusError::CursorUnavailable)?;
        let state: State =
            serde_json::from_slice(&bytes).map_err(|_| MemoryCensusError::CursorUnavailable)?;
        if !state.valid(self.namespaces.len()) {
            return Err(MemoryCensusError::CursorUnavailable);
        }
        Ok(state)
    }

    fn seal_state(&self, state: &State) -> Result<String, MemoryCensusError> {
        let body = Zeroizing::new(
            serde_json::to_vec(state).map_err(|_| MemoryCensusError::CursorUnavailable)?,
        );
        if body.len() > self.envelope_limit()? {
            return Err(MemoryCensusError::CursorUnavailable);
        }
        opaque_cursor::process_codec()
            .and_then(|codec| codec.seal_bytes(VERSION, PURPOSE, &self.fingerprint, body))
            .map_err(|_| MemoryCensusError::CursorUnavailable)
    }
}

#[cfg(test)]
mod tests;
