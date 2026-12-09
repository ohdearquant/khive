//! A replay too large for one write, written in units (ADR-223 Amendment 3): the units a
//! document is cut into, the ids the rows of each unit get, the marker that says a replay is in
//! progress, and the run that writes the units, resumes a stopped replay, refuses a namespace
//! whose rows no longer match the units the marker counts, and abandons a replay in progress.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use khive_runtime::RuntimeError;
use khive_storage::Entity;
use khive_types::{Details, KhiveError};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::super::params::Args;
use super::super::Ctx;
use crate::store::{invalid, lost_on, property_map, props, Writes, FORMS_MAX_OPS};
use crate::vocab::FORMS_REPLAY;

/// The operations the marker takes in one unit: its creation and its two key claims in the
/// first, one update or its removal in each later one.
pub(super) const MARKER_OPS: usize = 3;
/// The key every marker claims beside its own: one per namespace, so of two replays that start
/// at once only one first unit commits.
const REPLAY_KEY: &str = "forms/replay";
/// What a document with a row larger than one unit is refused with.
const ROW_TOO_LARGE: &str = "forms_replay_row_too_large";
/// The marker's state while the units are written.
const REPLAYING: &str = "replaying";
/// The marker's state while the rows of the written units are deleted.
const ABANDONING: &str = "abandoning";
/// What a run that loses a unit to a concurrent write is refused with.
const CONTENDED: &str = "forms_write_contended";
/// How many markers one read of the namespace's markers returns. The token may read other
/// namespaces, whose markers this read passes over.
const MARKER_PAGE: u32 = 100;
/// What `forms.replay` with `abandon: true` is refused with when the namespace holds no replay
/// in progress.
const NOT_IN_PROGRESS: &str = "forms_replay_not_in_progress";

#[cfg(test)]
tokio::task_local! {
    pub(super) static REMOVAL_KEY_ROWS: std::cell::RefCell<Vec<usize>>;
}

/// How a replay cuts its units, and after how many written units a test stops it.
/// `forms.replay` uses the default: units as large as one forms write, and no stop.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReplayLimits {
    /// The most operations one unit stages, the marker's included.
    pub(crate) unit_ops: usize,
    /// Return once this many units are written, as a run that ended there would.
    pub(crate) stop_after: Option<usize>,
}

impl Default for ReplayLimits {
    fn default() -> Self {
        Self {
            unit_ops: FORMS_MAX_OPS,
            stop_after: None,
        }
    }
}

impl ReplayLimits {
    /// The operations one unit's rows may stage: the unit's size less the marker's.
    pub(super) fn unit_capacity(self) -> usize {
        self.unit_ops.saturating_sub(MARKER_OPS).max(1)
    }
}

/// The ids a replay gives the rows it writes: drawn at random for a replay of one unit, and
/// derived from the replay id for a replay of more (Decision 4), so a later run finds the rows
/// an earlier one wrote.
pub(super) enum ReplayIds {
    Drawn,
    Derived(Uuid),
}

impl ReplayIds {
    pub(super) fn node(&self, key: &str) -> Uuid {
        self.id(|| format!("node:{key}"))
    }

    pub(super) fn edge(&self, index: usize) -> Uuid {
        self.id(|| format!("edge:{index}"))
    }

    pub(super) fn log(&self, index: usize) -> Uuid {
        self.id(|| format!("log:{index}"))
    }

    pub(super) fn log_link(&self, entry: usize, link: usize) -> Uuid {
        self.id(|| format!("log-link:{entry}:{link}"))
    }

    fn id(&self, label: impl FnOnce() -> String) -> Uuid {
        match self {
            Self::Drawn => Uuid::new_v4(),
            Self::Derived(replay) => derived_id(*replay, &label()),
        }
    }
}

/// The first 16 bytes of SHA-256 over `khive-forms-replay-v1`, a zero byte, the replay id and
/// `label`, with the version bits set to 8 and the variant bits to RFC 9562's.
pub(super) fn derived_id(replay: Uuid, label: &str) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(b"khive-forms-replay-v1");
    hash.update([0u8]);
    hash.update(replay.as_bytes());
    hash.update(label.as_bytes());
    let digest = hash.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

/// The lowercase hexadecimal SHA-256 of the document's canonical JSON bytes (Decision 2).
pub(super) fn digest(document: &Args) -> Result<String, RuntimeError> {
    let bytes = khive_types::canonical_json_bytes(&Value::Object(document.clone()))
        .map_err(|error| invalid(format!("the document could not be read as JSON: {error}")))?;
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// What one row of a replay writes, so a later run can find it.
pub(super) enum RowKind {
    /// A node, of this forms type.
    Node(String),
    /// An edge, a log entry's link included.
    Edge,
    /// A log entry.
    Note,
}

/// One node with its key claims, one edge, or one log entry with its links: the smallest part
/// of a replay a unit boundary does not cut.
pub(super) struct Row {
    pub(super) writes: Writes,
    pub(super) ids: Vec<(Uuid, RowKind)>,
}

/// A replay staged row by row, in the order the units write it.
pub(super) struct Staged {
    pub(super) rows: Vec<Row>,
    /// The document's counts, as the reply names them.
    pub(super) counts: Value,
}

/// The rows cut into consecutive units of at most `capacity` staged operations each. A row
/// larger than `capacity` is a unit of its own.
pub(super) fn units(rows: &[Row], capacity: usize) -> Vec<Range<usize>> {
    let mut units = Vec::new();
    let mut start = 0;
    let mut size = 0;
    for (index, row) in rows.iter().enumerate() {
        let ops = row.writes.staged();
        if index > start && size + ops > capacity {
            units.push(start..index);
            start = index;
            size = 0;
        }
        size += ops;
    }
    units.push(start..rows.len());
    units
}

/// Refuse, before anything is written, a replay with a row that stages more operations than one
/// unit holds beside the marker: its unit would pass the forms maximum after the units before it
/// had committed.
pub(super) fn refuse_oversized_rows(
    rows: &[Row],
    limits: ReplayLimits,
) -> Result<(), RuntimeError> {
    let capacity = limits.unit_capacity();
    let Some((index, row)) = rows
        .iter()
        .enumerate()
        .find(|(_, row)| row.writes.staged() > capacity)
    else {
        return Ok(());
    };
    let what = match row.ids.first().map(|(_, kind)| kind) {
        Some(RowKind::Node(entity_type)) => format!("a {entity_type} node"),
        Some(RowKind::Edge) => "an edge".to_owned(),
        Some(RowKind::Note) | None => "a log entry".to_owned(),
    };
    let operations = row.writes.staged();
    Err(KhiveError::invalid_input(format!(
        "{ROW_TOO_LARGE}: row {} of the replay, {what}, stages {operations} operations, more than the {capacity} one unit holds beside the replay's marker; nothing was written",
        index + 1
    ))
    .with_details(Details::new_owned([
        ("reason", ROW_TOO_LARGE.to_owned()),
        ("row", (index + 1).to_string()),
        ("operations", operations.to_string()),
        ("capacity", capacity.to_string()),
    ]))
    .into())
}

/// The marker of a replay in progress in the namespace (Decision 3).
pub(crate) struct Marker {
    entity: Entity,
    digest: String,
    units: usize,
    written: usize,
    state: String,
}

impl Marker {
    fn read(entity: Entity) -> Self {
        let properties = props(&entity);
        let text = |name: &str| {
            properties
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let count = |name: &str| {
            properties
                .get(name)
                .and_then(Value::as_u64)
                .and_then(|count| usize::try_from(count).ok())
                .unwrap_or_default()
        };
        Self {
            digest: text("digest"),
            units: count("units"),
            written: count("written"),
            state: text("state"),
            entity,
        }
    }

    /// Whether a replay of the document with `digest` resumes this one.
    pub(super) fn resumes(&self, digest: &str) -> bool {
        self.digest == digest && self.state == REPLAYING
    }

    /// Whether an abandon of the document with `digest` removes this replay, in either state.
    pub(super) fn abandons(&self, digest: &str) -> bool {
        self.digest == digest
    }

    pub(super) fn replay_id(&self) -> Uuid {
        self.entity.id
    }

    pub(super) fn written(&self) -> usize {
        self.written
    }
}

fn marker_key(digest: &str) -> String {
    format!("forms/replay/{digest}")
}

fn marker_properties(
    digest: &str,
    units: usize,
    written: usize,
    state: &str,
) -> Map<String, Value> {
    let mut properties = Map::new();
    properties.insert("digest".to_owned(), json!(digest));
    properties.insert("units".to_owned(), json!(units));
    properties.insert("written".to_owned(), json!(written));
    properties.insert("state".to_owned(), json!(state));
    properties
}

/// The marker of a replay in progress in the token's write namespace, if one is there.
pub(crate) async fn marker(ctx: &Ctx<'_>) -> Result<Option<Marker>, RuntimeError> {
    let written = ctx.token.namespace().as_str();
    let mut after = None;
    loop {
        let (page, next) = ctx
            .runtime
            .list_entities_after(
                ctx.token,
                Some("concept"),
                Some(FORMS_REPLAY),
                &[],
                after,
                MARKER_PAGE,
            )
            .await?;
        let held = page.into_iter().find(|entity| {
            entity.namespace == written
                && entity.deleted_at.is_none()
                && entity.merged_into.is_none()
                && entity.entity_type.as_deref() == Some(FORMS_REPLAY)
        });
        if let Some(entity) = held {
            return Ok(Some(Marker::read(entity)));
        }
        if next.is_none() {
            return Ok(None);
        }
        after = next;
    }
}

/// `forms_replay_in_progress`: the namespace holds a replay that has not finished, so a forms
/// verb would answer from a half-written namespace (Decision 5).
pub(crate) fn in_progress(marker: &Marker) -> RuntimeError {
    KhiveError::conflict(format!(
        "forms_replay_in_progress: the namespace holds a replay of document {} that is {}, with {} of {} units written; a forms.replay of the same document finishes it, and nothing was written",
        marker.digest, marker.state, marker.written, marker.units
    ))
    .with_details(Details::new_owned([
        ("reason", "forms_replay_in_progress".to_owned()),
        ("digest", marker.digest.clone()),
        ("state", marker.state.clone()),
        ("written", marker.written.to_string()),
        ("units", marker.units.to_string()),
    ]))
    .into()
}

/// Whether `forms.replay` was asked to abandon the replay of its document (Decision 7). Absent
/// or `false` is a plain replay.
pub(super) fn abandon_requested(args: &Args) -> Result<bool, RuntimeError> {
    match args.get("abandon") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(false),
        Some(Value::Bool(true)) => Ok(true),
        Some(other) => Err(invalid(format!("abandon is true or false, not {other}"))),
    }
}

/// `forms_replay_not_in_progress`: an abandon found no replay to remove.
pub(super) fn not_in_progress(digest: &str) -> RuntimeError {
    KhiveError::invalid_input(format!(
        "{NOT_IN_PROGRESS}: the namespace holds no replay in progress, so there is no replay of document {digest} to abandon, and nothing was written"
    ))
    .with_details(Details::new_owned([
        ("reason", NOT_IN_PROGRESS.to_owned()),
        ("digest", digest.to_owned()),
    ]))
    .into()
}

/// Refuse every forms verb but `forms.replay` while the namespace holds a replay in progress.
pub(crate) async fn refuse_while_replaying(ctx: &Ctx<'_>) -> Result<(), RuntimeError> {
    match marker(ctx).await? {
        Some(marker) => Err(in_progress(&marker)),
        None => Ok(()),
    }
}

/// `forms_replay_diverged`: a row of a written unit is missing or has another type, or a row
/// of an unwritten unit is already present, so the namespace is not what the marker counts.
fn diverged(
    digest: &str,
    unit: usize,
    units: usize,
    written: usize,
    what: &str,
    written_unit: bool,
) -> RuntimeError {
    let found = if written_unit {
        "is missing or has another type"
    } else {
        "is already present"
    };
    KhiveError::conflict(format!(
        "forms_replay_diverged: {what} of unit {} of {units} {found}, though the replay of document {digest} has {written} units written; nothing was written",
        unit + 1
    ))
    .with_details(Details::new_owned([
        ("reason", "forms_replay_diverged".to_owned()),
        ("digest", digest.to_owned()),
        ("unit", (unit + 1).to_string()),
        ("written", written.to_string()),
        ("units", units.to_string()),
    ]))
    .into()
}

/// Check every row of every unit against the store: the rows of the first `written` units are
/// present with their types, and no row of a later unit is (Decision 6).
async fn check_rows(
    ctx: &Ctx<'_>,
    rows: &[Row],
    units: &[Range<usize>],
    written: usize,
    digest: &str,
) -> Result<(), RuntimeError> {
    for (unit, range) in units.iter().enumerate() {
        let written_unit = unit < written;
        let refuse = |what: &str| diverged(digest, unit, units.len(), written, what, written_unit);
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        let mut notes = Vec::new();
        for row in &rows[range.clone()] {
            for (id, kind) in &row.ids {
                match kind {
                    RowKind::Node(entity_type) => nodes.push((*id, entity_type.as_str())),
                    RowKind::Edge => edges.push(*id),
                    RowKind::Note => notes.push(*id),
                }
            }
        }
        let mut present: HashMap<Uuid, Option<String>> = HashMap::new();
        for chunk in nodes.chunks(500) {
            let ids: Vec<Uuid> = chunk.iter().map(|(id, _)| *id).collect();
            for entity in ctx.runtime.get_entities_by_ids(ctx.token, &ids).await? {
                if entity.deleted_at.is_none() {
                    present.insert(entity.id, entity.entity_type);
                }
            }
        }
        for (id, entity_type) in &nodes {
            let matches = match present.get(id) {
                Some(held) => written_unit && held.as_deref() == Some(*entity_type),
                None => !written_unit,
            };
            if !matches {
                return Err(refuse("a node"));
            }
        }
        let found = ctx.runtime.get_edges_by_id(ctx.token, &edges).await?;
        if found.iter().any(|edge| edge.is_some() != written_unit) {
            return Err(refuse("an edge"));
        }
        for id in &notes {
            let live = ctx
                .runtime
                .get_note_including_deleted(ctx.token, *id)
                .await?
                .is_some_and(|note| note.deleted_at.is_none());
            if live != written_unit {
                return Err(refuse("a log entry"));
            }
        }
    }
    Ok(())
}

/// A unit this run lost to another run of the same replay ends this run: the other run wrote
/// that unit, and this one writes nothing more (acceptance arm 8). A row the unit lost on is
/// named by its entity id only where the caller may see an entity key's holder.
fn lost_unit(ctx: &Ctx<'_>, error: RuntimeError, unit: usize) -> RuntimeError {
    match lost_on(&error) {
        Some(lost) => {
            let lost = match lost.strip_prefix("entity ") {
                Some(_)
                    if !ctx
                        .registry
                        .allows_entity_key_disclosure(ctx.token, "concept") =>
                {
                    "an entity the write updates".to_owned()
                }
                _ => lost,
            };
            contended_unit(lost, unit)
        }
        None => error,
    }
}

fn contended_unit(lost: String, unit: usize) -> RuntimeError {
    KhiveError::conflict(format!(
        "{CONTENDED}: a concurrent write changed {lost} before this run wrote unit {}, so this run wrote nothing more; a forms.replay of the same document resumes the replay",
        unit + 1
    ))
    .with_details(Details::new_owned([
        ("reason", CONTENDED.to_owned()),
        ("lost_on", lost),
    ]))
    .into()
}

/// The marker as this run expects to find it before writing unit `unit`, read again so the
/// update or removal is guarded by what is stored now.
async fn current_marker(
    ctx: &Ctx<'_>,
    replay: Uuid,
    digest: &str,
    unit: usize,
) -> Result<Entity, RuntimeError> {
    marker_at(ctx, replay, digest, unit, REPLAYING, unit).await
}

/// The marker of replay `replay`, read again, provided it still counts `written` units in
/// `state`; otherwise another run moved it, and this run's write of `unit` is lost.
async fn marker_at(
    ctx: &Ctx<'_>,
    replay: Uuid,
    digest: &str,
    written: usize,
    state: &str,
    unit: usize,
) -> Result<Entity, RuntimeError> {
    let lost = |what: String| {
        lost_unit(
            ctx,
            crate::store::lost_error(&what, "the replay's marker moved"),
            unit,
        )
    };
    let entity = match ctx.runtime.get_entity(ctx.token, replay).await {
        Ok(entity) => entity,
        Err(RuntimeError::NotFound(_)) => return Err(lost("the replay's marker".to_owned())),
        Err(error) => return Err(error),
    };
    let marker = Marker::read(entity);
    if marker.digest != digest || marker.state != state || marker.written != written {
        return Err(lost(format!(
            "the replay's marker, which counts {} units written",
            marker.written
        )));
    }
    Ok(marker.entity)
}

/// Resume the replay `replay` of the document with `digest`, whose marker counts `written`
/// units: check that the namespace holds exactly the rows of those units, then write the rest.
/// A check that fails because another run of the replay wrote a unit since the marker was read
/// is that run's lost write, not a divergence.
pub(super) async fn resume(
    ctx: &Ctx<'_>,
    staged: Staged,
    digest: &str,
    replay: Uuid,
    written: usize,
    limits: ReplayLimits,
) -> Result<Value, RuntimeError> {
    let units = units(&staged.rows, limits.unit_capacity());
    if let Err(refused) = check_rows(ctx, &staged.rows, &units, written, digest).await {
        return Err(match marker(ctx).await? {
            Some(held)
                if held.replay_id() == replay
                    && held.written == written
                    && held.state == REPLAYING =>
            {
                refused
            }
            _ => lost_unit(
                ctx,
                crate::store::lost_error(
                    "the replay's marker",
                    "another run of this replay wrote a unit after this run read the marker",
                ),
                written,
            ),
        });
    }
    write_units(ctx, staged, digest, replay, written, limits).await
}

/// Write the units of `staged` from unit `written` on, each in one transaction with its marker
/// update: the first creates the marker, the last removes it.
pub(super) async fn write_units(
    ctx: &Ctx<'_>,
    staged: Staged,
    digest: &str,
    replay: Uuid,
    mut written: usize,
    limits: ReplayLimits,
) -> Result<Value, RuntimeError> {
    let units = units(&staged.rows, limits.unit_capacity());
    let total = units.len();
    let mut rows = staged.rows.into_iter();
    let unit_writes: Vec<Writes> = units
        .iter()
        .map(|range| {
            let mut writes = Writes::new(ctx.token);
            for row in rows.by_ref().take(range.len()) {
                writes.append(row.writes);
            }
            writes
        })
        .collect();
    let mut warnings = Vec::new();
    let mut seen = HashSet::new();
    for rows_of_unit in unit_writes.into_iter().skip(written) {
        let mut writes = Writes::new(ctx.token);
        if written == 0 {
            writes.create_entity_with_id(
                replay,
                FORMS_REPLAY,
                "forms replay",
                None,
                property_map(marker_properties(digest, total, 1, REPLAYING))?,
            );
            writes.add_key(replay, marker_key(digest));
            writes.add_key(replay, REPLAY_KEY.to_owned());
        } else {
            let current = current_marker(ctx, replay, digest, written).await?;
            if written + 1 == total {
                writes.delete_entity(&current, vec![marker_key(digest), REPLAY_KEY.to_owned()])?;
            } else {
                writes.update_entity(
                    &current,
                    None,
                    None,
                    Some(marker_properties(digest, total, written + 1, REPLAYING)),
                )?;
            }
        }
        writes.append(rows_of_unit);
        let committed = writes
            .commit(ctx.runtime, ctx.registry, ctx.token)
            .await
            .map_err(|error| lost_unit(ctx, error, written))?;
        if let Some(warning) = committed.index_warning {
            if seen.insert(warning.clone()) {
                warnings.push(warning);
            }
        }
        written += 1;
        if written < total && limits.stop_after == Some(written) {
            return Ok(json!({
                "replayed": false,
                "digest": digest,
                "units": total,
                "written": written,
                "warnings": warnings,
            }));
        }
    }
    Ok(json!({
        "replayed": true,
        "counts": staged.counts,
        "units": total,
        "warnings": warnings,
    }))
}

/// Abandon the replay `held` of the document with `digest`, staged as `staged` (Decision 7):
/// delete the rows of its written units, last written first, one unit per write, each with its
/// marker update. The first write sets the marker's state to `abandoning`, and the last removes
/// the marker. Only the rows the store still holds are deleted, so a stopped abandon is finished
/// by the same call.
pub(super) async fn abandon(
    ctx: &Ctx<'_>,
    staged: Staged,
    digest: &str,
    held: &Marker,
    limits: ReplayLimits,
) -> Result<Value, RuntimeError> {
    let units = units(&staged.rows, limits.unit_capacity());
    let replay = held.replay_id();
    let mut remaining = held.written.min(units.len());
    let mut state = held.state.clone();
    let mut done = 0;
    let mut warnings = Vec::new();
    let mut seen = HashSet::new();
    while remaining > 0 {
        let unit = remaining - 1;
        let current = marker_at(ctx, replay, digest, remaining, &state, unit).await?;
        let mut writes = Writes::new(ctx.token);
        if remaining == 1 {
            writes.delete_entity(&current, vec![marker_key(digest), REPLAY_KEY.to_owned()])?;
        } else {
            writes.update_entity(
                &current,
                None,
                None,
                Some(marker_properties(digest, held.units, unit, ABANDONING)),
            )?;
        }
        stage_removal(ctx, &staged.rows[units[unit].clone()], &mut writes).await?;
        let committed = writes
            .commit(ctx.runtime, ctx.registry, ctx.token)
            .await
            .map_err(|error| lost_unit(ctx, error, unit))?;
        if let Some(warning) = committed.index_warning {
            if seen.insert(warning.clone()) {
                warnings.push(warning);
            }
        }
        remaining = unit;
        state = ABANDONING.to_owned();
        done += 1;
        if remaining > 0 && limits.stop_after == Some(done) {
            return Ok(json!({
                "abandoned": false,
                "digest": digest,
                "units": held.units,
                "written": remaining,
                "warnings": warnings,
            }));
        }
    }
    Ok(json!({
        "abandoned": true,
        "digest": digest,
        "units": held.units,
        "warnings": warnings,
    }))
}

/// Stage the removal of every row of `rows` the store holds: the edges and links first, then
/// the log entries, then the nodes. A node is deleted with the keys the store holds for it, not
/// the keys its unit claimed, so a node whose keys were changed by hand since is still removed.
async fn stage_removal(
    ctx: &Ctx<'_>,
    rows: &[Row],
    writes: &mut Writes,
) -> Result<(), RuntimeError> {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut notes = Vec::new();
    for row in rows {
        for (id, kind) in &row.ids {
            match kind {
                RowKind::Node(_) => nodes.push(*id),
                RowKind::Edge => edges.push(*id),
                RowKind::Note => notes.push(*id),
            }
        }
    }
    let mut keys: HashMap<Uuid, Vec<String>> = HashMap::new();
    let held_keys = ctx
        .runtime
        .held_entity_keys_for_ids(ctx.token, &nodes)
        .await?;
    #[cfg(test)]
    let _ = REMOVAL_KEY_ROWS.try_with(|counts| counts.borrow_mut().push(held_keys.len()));
    for held in held_keys {
        keys.entry(held.entity_id).or_default().push(held.key);
    }
    for edge in ctx
        .runtime
        .get_edges_by_id(ctx.token, &edges)
        .await?
        .into_iter()
        .flatten()
    {
        writes.delete_edge(&edge)?;
    }
    for id in notes {
        let held = ctx
            .runtime
            .get_note_including_deleted(ctx.token, id)
            .await?;
        if let Some(note) = held.filter(|note| note.deleted_at.is_none()) {
            writes.delete_note(&note)?;
        }
    }
    for chunk in nodes.chunks(500) {
        for entity in ctx.runtime.get_entities_by_ids(ctx.token, chunk).await? {
            if entity.deleted_at.is_none() {
                let claimed = keys.remove(&entity.id).unwrap_or_default();
                writes.delete_entity(&entity, claimed)?;
            }
        }
    }
    Ok(())
}
