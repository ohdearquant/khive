//! Recognition of the immutable SQLite attachment-sweep fence.

/// Native message emitted by migration 047's attachment ownership fences.
///
/// Historical migration bytes stay unchanged. A consistency test pins all four
/// triggers to this message; runtime consumers use the typed predicate below.
pub const ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE: &str =
    "content_ref is reserved by an active blob sweep";

/// Whether a native driver source is the attachment sweep trigger's refusal.
///
/// This recognizes only SQLite's `SQLITE_CONSTRAINT_TRIGGER` with the exact
/// migration message, never a rendered string from an unrelated error. The
/// original error and its SQLite write-stage evidence remain untouched.
/// Callers must separately verify the attachment operation and known noncommit
/// wrappers; this predicate does not establish settlement or retry policy.
pub fn is_attachment_blob_sweep_fence(source: &(dyn std::error::Error + 'static)) -> bool {
    matches!(
        source.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::SqliteFailure(code, Some(message)))
            if code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER
                && message == ATTACHMENT_BLOB_SWEEP_FENCE_MESSAGE
    )
}

#[cfg(test)]
#[path = "attachment_fence_tests.rs"]
mod tests;
