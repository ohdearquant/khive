//! Process-local encrypted continuation for screened neighbor windows.

use std::cmp::Ordering;
use std::sync::OnceLock;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chacha20poly1305::{AeadInOut, KeyInit, Tag, XChaCha20Poly1305, XNonce};
use khive_storage::types::{NeighborCursor, NeighborQuery};
use khive_types::{Details, KhiveError};
use rand::{rngs::SysRng, TryRng};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    KgNeighborRead, KgNeighborWindow, KhiveRuntime, MailboxView, NamespaceToken, RuntimeError,
};

const VERSION: u8 = 1;
const NONCE_BYTES: usize = 24;
const CURSOR_BYTES: usize = 40;
const TAG_BYTES: usize = 16;
const ENVELOPE_BYTES: usize = 1 + NONCE_BYTES + CURSOR_BYTES + TAG_BYTES;
const ENCODED_BYTES: usize = 108;
const PURPOSE: &[u8] = b"khive.neighbors.continuation.v1";

/// Effective neighbor selection and presentation, before scan-window widening.
pub struct NeighborCursorQuery<'a> {
    pub query: &'a NeighborQuery,
    pub neighbor_kinds: Option<&'a [String]>,
    pub projection: &'a str,
    pub include_entity_type: bool,
}

/// Authorized request binding for a process-local continuation. No raw IDs or
/// key material are exposed by formatting or serialization.
pub struct NeighborCursorScope {
    fingerprint: [u8; 32],
    selection: [u8; 32],
}

/// A resume boundary whose screened identifiers stay inside the runtime.
///
/// ```compile_fail
/// use khive_runtime::NeighborContinuation;
/// fn expose(cursor: &NeighborContinuation) { println!("{cursor:?}"); }
/// ```
#[derive(Clone)]
pub struct NeighborContinuation {
    cursor: NeighborCursor,
    fingerprint: [u8; 32],
}

/// Runtime-fetched rows retained behind an immutable inspection boundary.
/// A caller cannot turn a mutable public window into this proof of provenance.
///
/// ```compile_fail
/// use khive_runtime::{KgNeighborScan, KgNeighborWindow};
/// fn forge(window: KgNeighborWindow) { let _ = KgNeighborScan(window); }
/// ```
pub struct KgNeighborScan(pub(crate) KgNeighborWindow);

impl KgNeighborScan {
    /// Inspect only rows that already passed the destination screen.
    pub fn window(&self) -> &KgNeighborWindow {
        &self.0
    }

    /// Keep at most `maximum` fetched rows accepted by a consumer's current
    /// view, preserving their order and the private raw scan watermark. Release
    /// discarded hits and kind hints before retaining scans across namespaces.
    /// The predicate can only inspect actual screened rows; it cannot add rows.
    pub fn retain_hits(
        mut self,
        mut permitted: impl FnMut(&khive_storage::types::NeighborHit) -> bool,
        maximum: Option<usize>,
    ) -> Self {
        let mut kept = 0;
        self.0.hits.retain(|hit| {
            if maximum.is_some_and(|maximum| kept >= maximum) || !permitted(hit) {
                return false;
            }
            kept += 1;
            true
        });
        self.0.hits.shrink_to_fit();
        let ids: std::collections::HashSet<_> = self.0.hits.iter().map(|hit| hit.node_id).collect();
        self.0.entity_kinds.retain(|id, _| ids.contains(id));
        self.0.entity_kinds.shrink_to_fit();
        self
    }

    /// Return the fetched screened window without an additional prefix restriction.
    pub fn into_window(self) -> KgNeighborWindow {
        self.0
    }

    /// Restrict runtime-fetched rows to the common examined prefix. Caller
    /// supplied hits never enter the private boundary comparison.
    pub fn into_prefix(
        mut self,
        scope: &NeighborCursorScope,
        boundary: &NeighborContinuation,
    ) -> Result<KgNeighborWindow, RuntimeError> {
        if boundary.fingerprint != scope.fingerprint || self.0.scan_selection != scope.selection {
            return Err(cannot_open());
        }
        self.0.hits.retain(|hit| !boundary.cursor.is_after(hit));
        let kept: std::collections::HashSet<_> =
            self.0.hits.iter().map(|hit| hit.node_id).collect();
        self.0.entity_kinds.retain(|id, _| kept.contains(id));
        Ok(self.0)
    }
}

pub(crate) fn compare_cursors(a: &NeighborCursor, b: &NeighborCursor) -> Ordering {
    b.weight
        .partial_cmp(&a.weight)
        .unwrap_or(Ordering::Equal)
        .then(a.node_id.cmp(&b.node_id))
        .then(a.edge_id.cmp(&b.edge_id))
}

impl NeighborContinuation {
    /// Whether this boundary precedes another boundary from the same request.
    pub fn precedes(&self, other: &Self) -> Result<bool, RuntimeError> {
        if self.fingerprint != other.fingerprint {
            return Err(cannot_open());
        }
        Ok(compare_cursors(&self.cursor, &other.cursor).is_lt())
    }
}

fn cannot_open() -> RuntimeError {
    KhiveError::unavailable(
        "neighbor_cursor_unavailable: This neighbor cursor can expire when the process restarts or is replaced by a deploy. List again from the start without after.",
    )
    .with_details(Details::new_owned(vec![("reason", "neighbor_cursor_unavailable".to_owned())]))
    .into()
}

fn key_unavailable() -> RuntimeError {
    RuntimeError::Internal(
        "neighbor_cursor_unavailable: continuation encryption is unavailable".into(),
    )
}

fn digest(value: serde_json::Value) -> [u8; 32] {
    Sha256::digest(value.to_string().as_bytes()).into()
}

pub(crate) fn selection(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    anchor: Uuid,
    query: &NeighborQuery,
    kinds: Option<&[String]>,
) -> [u8; 32] {
    let mut namespaces: Vec<_> = token
        .visible_namespaces()
        .iter()
        .map(|ns| ns.as_str())
        .collect();
    namespaces.sort_unstable();
    let mut relations: Vec<_> = query
        .relations
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(ToString::to_string)
        .collect();
    relations.sort_unstable();
    relations.dedup();
    let mut kinds = kinds.unwrap_or_default().to_vec();
    kinds.sort_unstable();
    kinds.dedup();
    digest(json!({
        "runtime": runtime.neighbor_cursor_domain,
        "backend": runtime.backend_id().as_str(),
        "anchor": anchor,
        "actor": token.actor(),
        "verified_actor": token.verified_actor(),
        "namespace": token.namespace().as_str(),
        "read_namespaces": namespaces,
        "direction": query.direction,
        "relations": relations,
        "min_weight": query.min_weight,
        "neighbor_kinds": kinds,
    }))
}

impl NeighborCursorScope {
    /// Construct after mailbox authorization and before widening the physical
    /// scan limit. The query limit is the effective page request, not a scan cap.
    pub fn new(
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        anchor: Uuid,
        query: NeighborCursorQuery<'_>,
        mailbox: &MailboxView,
    ) -> Result<Self, RuntimeError> {
        if query
            .query
            .min_weight
            .is_some_and(|weight| !weight.is_finite())
        {
            return Err(RuntimeError::InvalidInput(
                "neighbors min_weight must be finite".into(),
            ));
        }
        let selection = selection(runtime, token, anchor, query.query, query.neighbor_kinds);
        let fingerprint = digest(json!({
            "selection": selection,
            "limit": query.query.limit,
            "projection": query.projection,
            "include_entity_type": query.include_entity_type,
            "mailbox_actor": mailbox.actor_id,
            "mailbox_delegated": mailbox.delegated,
        }));
        Ok(Self {
            fingerprint,
            selection,
        })
    }

    /// Capture a private scan watermark. The scope binds the token's whole
    /// read set; a namespace option narrows only this scan. None means this
    /// scan's selected namespaces were exhausted. Callers combining narrowed
    /// scans must choose their earliest boundary; one scan does not cover the
    /// other namespaces. Remaining visible hits are still paged normally.
    pub fn scan_boundary(
        &self,
        scan: &KgNeighborScan,
    ) -> Result<Option<NeighborContinuation>, RuntimeError> {
        if self.selection != scan.0.scan_selection {
            return Err(cannot_open());
        }
        Ok(scan.0.scan_boundary.map(|cursor| NeighborContinuation {
            cursor,
            fingerprint: self.fingerprint,
        }))
    }

    /// Seal a boundary for this request. Tokens last only for the issuing
    /// process and runtime binding; no durable keys or per-cursor state exist.
    /// When combining narrowed scans within the token's whole read set, seal
    /// their earliest boundary, not a boundary from just one selected namespace.
    pub fn seal(&self, cursor: &NeighborContinuation) -> Result<String, RuntimeError> {
        if cursor.fingerprint != self.fingerprint {
            return Err(cannot_open());
        }
        process_codec()?.seal(cursor.cursor, &self.fingerprint)
    }

    /// Open only the encrypted format. A legacy visible JSON cursor remains
    /// the caller's existing separate path, never a fallback after this fails.
    pub fn open(&self, encoded: &str) -> Result<NeighborContinuation, RuntimeError> {
        let cursor = process_codec()?.open(encoded, &self.fingerprint)?;
        Ok(NeighborContinuation {
            cursor,
            fingerprint: self.fingerprint,
        })
    }

    pub(crate) fn resume(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        anchor: Uuid,
        options: &mut KgNeighborRead,
        cursor: &NeighborContinuation,
    ) -> Result<(), RuntimeError> {
        if options
            .query
            .min_weight
            .is_some_and(|weight| !weight.is_finite())
        {
            return Err(RuntimeError::InvalidInput(
                "neighbors min_weight must be finite".into(),
            ));
        }
        if cursor.fingerprint != self.fingerprint
            || self.selection
                != selection(
                    runtime,
                    token,
                    anchor,
                    &options.query,
                    options.neighbor_kinds.as_deref(),
                )
            || options.after.is_some()
        {
            return Err(cannot_open());
        }
        options.after = Some(cursor.cursor);
        Ok(())
    }
}

struct CursorCodec(Zeroizing<[u8; 32]>);

fn process_codec() -> Result<&'static CursorCodec, RuntimeError> {
    static CODEC: OnceLock<Result<CursorCodec, ()>> = OnceLock::new();
    CODEC
        .get_or_init(|| {
            let mut key = Zeroizing::new([0; 32]);
            SysRng.try_fill_bytes(key.as_mut()).map_err(|_| ())?;
            Ok(CursorCodec(key))
        })
        .as_ref()
        .map_err(|_| key_unavailable())
}

impl CursorCodec {
    fn aad(fingerprint: &[u8; 32]) -> Vec<u8> {
        [PURPOSE, &[VERSION], fingerprint.as_slice()].concat()
    }

    fn seal(&self, cursor: NeighborCursor, fingerprint: &[u8; 32]) -> Result<String, RuntimeError> {
        if !cursor.weight.is_finite() {
            return Err(cannot_open());
        }
        let cipher =
            XChaCha20Poly1305::new_from_slice(self.0.as_ref()).map_err(|_| key_unavailable())?;
        let mut nonce = [0; NONCE_BYTES];
        SysRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| key_unavailable())?;
        let mut body = Zeroizing::new(Vec::with_capacity(CURSOR_BYTES));
        body.extend_from_slice(&cursor.weight.to_be_bytes());
        body.extend_from_slice(cursor.node_id.as_bytes());
        body.extend_from_slice(cursor.edge_id.as_bytes());
        let tag = cipher
            .encrypt_inout_detached(
                &XNonce::from(nonce),
                &Self::aad(fingerprint),
                body.as_mut_slice().into(),
            )
            .map_err(|_| key_unavailable())?;
        let mut envelope = Vec::with_capacity(ENVELOPE_BYTES);
        envelope.push(VERSION);
        envelope.extend_from_slice(&nonce);
        envelope.extend_from_slice(&body);
        envelope.extend_from_slice(&tag);
        Ok(URL_SAFE_NO_PAD.encode(envelope))
    }

    fn open(&self, encoded: &str, fingerprint: &[u8; 32]) -> Result<NeighborCursor, RuntimeError> {
        if encoded.len() != ENCODED_BYTES {
            return Err(cannot_open());
        }
        let envelope = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| cannot_open())?;
        if envelope.len() != ENVELOPE_BYTES
            || envelope[0] != VERSION
            || URL_SAFE_NO_PAD.encode(&envelope) != encoded
        {
            return Err(cannot_open());
        }
        let nonce_end = 1 + NONCE_BYTES;
        let tag_start = nonce_end + CURSOR_BYTES;
        let nonce: &XNonce = (&envelope[1..nonce_end])
            .try_into()
            .map_err(|_| cannot_open())?;
        let tag: &Tag = (&envelope[tag_start..])
            .try_into()
            .map_err(|_| cannot_open())?;
        let cipher =
            XChaCha20Poly1305::new_from_slice(self.0.as_ref()).map_err(|_| key_unavailable())?;
        let mut body = Zeroizing::new(envelope[nonce_end..tag_start].to_vec());
        cipher
            .decrypt_inout_detached(
                nonce,
                &Self::aad(fingerprint),
                body.as_mut_slice().into(),
                tag,
            )
            .map_err(|_| cannot_open())?;
        let cursor = NeighborCursor {
            weight: f64::from_be_bytes(body[..8].try_into().map_err(|_| cannot_open())?),
            node_id: Uuid::from_slice(&body[8..24]).map_err(|_| cannot_open())?,
            edge_id: Uuid::from_slice(&body[24..]).map_err(|_| cannot_open())?,
        };
        if !cursor.weight.is_finite() {
            return Err(cannot_open());
        }
        Ok(cursor)
    }
}

#[cfg(test)]
#[path = "neighbor_cursor_tests.rs"]
mod tests;
