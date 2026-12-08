//! Reading the namespace for a forms write and trying again when a concurrent write beat it.

use khive_runtime::RuntimeError;
use khive_types::{Details, KhiveError};
use serde_json::Value;

use super::Ctx;
use crate::store::{lost_on, DocumentReads, Graph, WORDING_KEY_PREFIX};

/// The most times a forms write reads the namespace and tries again after a
/// concurrent write changed what it read.
const WRITE_ATTEMPTS: usize = 3;

/// Run `attempt` on a fresh read of the namespace until it commits or is
/// refused. An attempt that a concurrent write beat wrote nothing, so the
/// next one sees that write as a later call would. After `WRITE_ATTEMPTS`
/// such attempts the write is refused as `forms_write_contended`.
pub(super) async fn attempts<F, Fut>(ctx: &Ctx<'_>, attempt: F) -> Result<Value, RuntimeError>
where
    F: FnMut(Graph) -> Fut,
    Fut: std::future::Future<Output = Result<Value, RuntimeError>>,
{
    attempts_reading(ctx, None, attempt).await
}

/// [`attempts`], each attempt reading what `reads` names in place of the whole namespace. An
/// attempt that asked its graph for edges the read did not make answered from an empty edge
/// list and committed nothing ([`Graph::answered_from_reads`]); its answer is dropped and the
/// write reads the whole namespace from then on.
pub(super) async fn attempts_reading<F, Fut>(
    ctx: &Ctx<'_>,
    mut reads: Option<&DocumentReads>,
    mut attempt: F,
) -> Result<Value, RuntimeError>
where
    F: FnMut(Graph) -> Fut,
    Fut: std::future::Future<Output = Result<Value, RuntimeError>>,
{
    let mut last = String::new();
    let mut lost = 0;
    while lost < WRITE_ATTEMPTS {
        let graph = match reads {
            Some(reads) => Graph::load_for_document(ctx.runtime, ctx.token, reads).await?,
            None => Graph::load_written(ctx.runtime, ctx.token).await?,
        };
        let miss = graph.edge_miss();
        let result = attempt(graph).await;
        if result.is_err() && miss.happened() {
            reads = None;
            continue;
        }
        lost += 1;
        match result.as_ref().err().and_then(lost_on) {
            Some(what) => last = what,
            None => return result,
        }
    }
    Err(contended(ctx, &last).await)
}

/// `forms_write_contended`: every attempt lost to a concurrent write. It names
/// what the last attempt lost on, and for a wording the wording and the
/// field holding it where the caller may see it.
async fn contended(ctx: &Ctx<'_>, lost: &str) -> RuntimeError {
    let disclose = ctx
        .registry
        .allows_entity_key_disclosure(ctx.token, "concept");
    // A row a write lost on is named by its entity id, which the caller sees only where it
    // may see a wording holder's.
    let lost = match lost.strip_prefix("entity ") {
        Some(_) if !disclose => "an entity the write updates",
        _ => lost,
    };
    let mut pairs = vec![
        ("reason", "forms_write_contended".to_owned()),
        ("lost_on", lost.to_owned()),
    ];
    if let Some(wording) = lost.strip_prefix(WORDING_KEY_PREFIX) {
        pairs.push(("wording", wording.to_owned()));
        if disclose {
            if let Ok(Some(holder)) = ctx
                .runtime
                .get_entity_by_key(ctx.token, "concept", lost)
                .await
            {
                pairs.push(("existing_id", holder.id.to_string()));
            }
        }
    }
    KhiveError::conflict(format!(
        "forms_write_contended: {WRITE_ATTEMPTS} attempts lost to concurrent writes on {lost}; nothing was written"
    ))
    .with_details(Details::new_owned(pairs))
    .into()
}
