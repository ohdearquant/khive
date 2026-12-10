//! Reads of an operation opened with no type and typed afterwards by a typing record (ADR-222
//! A15.9). The records written before the typing record are not rewritten: each read places
//! them on the bound version, computed and not written, as a variant is (A5.2).

use super::proposing::read_names;
use super::{place_act, Applied, Loaded, OperationType, Payload, Placement, Target};

/// The records a frontier or a check reads on an operation typed by a typing record: the typing
/// record left out, and each record before it read against the bound version. A binding takes the
/// version's slot that carries its role and qualifier, and one that no slot carries is left out.
/// An observation is kept when its word is a status word of the version, without the records it
/// sent back. An act is placed by A3.6's fit rule on the records read before it, and is left out
/// when it fits no step or only steps an activate rule conditions: it is history, and `conform`
/// lists it. Facts, documents and goals are kept as recorded. An operation opened with a type
/// reads its records as they are.
pub(super) fn typed_view(loaded: &Loaded, records: Vec<Applied>) -> Result<Vec<Applied>, String> {
    let Some(typed_by) = &loaded.typed_by else {
        return Ok(records);
    };
    let from = typed_by.sequence;
    let records = earlier_named(loaded, &loaded.definition, from, without_typing(records));
    let mut view: Vec<Applied> = Vec::with_capacity(records.len());
    for mut record in records {
        if record.sequence > from {
            view.push(record);
            continue;
        }
        match &mut record.payload {
            Payload::Binding { role: Some(_), .. } => continue,
            Payload::Observation { word, about, .. } => {
                if !loaded
                    .definition
                    .status_words
                    .iter()
                    .any(|held| held == word)
                {
                    continue;
                }
                *about = None;
            }
            Payload::Act {
                placed,
                steps,
                document,
                document_type,
                ..
            } => {
                let Some(placed) = placed.as_ref() else {
                    continue;
                };
                match place_act(&loaded.definition, &loaded.step_types, &view, placed)? {
                    Placement::On(on) => {
                        *steps = on;
                        *document = None;
                        *document_type = None;
                    }
                    Placement::Ambiguous(_) | Placement::Unplaced => continue,
                }
            }
            _ => {}
        }
        view.push(record);
    }
    Ok(view)
}

/// The records `conform` reads against `version`. On an operation typed by a typing record, the
/// records before it are read in the names of `version` as an operation opened with no type
/// reads them, and the records after it as the pinned version's own when `pinned`, else in the
/// names of `version` (A15.9, A23.6), each kept in its place. Any other operation is read as
/// before: as recorded when `pinned`, else in the names of `version`.
pub(super) fn conform_names(
    target: &Target,
    version: &OperationType,
    records: Vec<Applied>,
    pinned: bool,
) -> Vec<Applied> {
    let records = without_typing(records);
    let typed = match target {
        Target::Typed(loaded) => loaded
            .typed_by
            .as_ref()
            .map(|typed_by| (loaded, typed_by.sequence)),
        Target::Untyped { .. } => None,
    };
    let Some((loaded, from)) = typed else {
        return if pinned {
            records
        } else {
            read_names(target, version, records)
        };
    };
    let records = earlier_named(loaded, version, from, records);
    if pinned {
        return records;
    }
    rename_where(
        records,
        |record| record.sequence > from,
        |later| read_names(target, version, later),
    )
}

/// What a write reads of an operation typed by a typing record: the bindings written before it,
/// each on the slot of the bound version that carries its role and qualifier (A15.9).
pub(super) struct EarlierBindings {
    untyped: Target,
    version: OperationType,
    from: i64,
}

impl EarlierBindings {
    pub(super) fn of(target: &Target) -> Option<Self> {
        let Target::Typed(loaded) = target else {
            return None;
        };
        let typed_by = loaded.typed_by.as_ref()?;
        Some(Self {
            untyped: Target::Untyped {
                operation_id: loaded.operation_id.clone(),
                namespace: loaded.namespace.clone(),
            },
            version: loaded.definition.clone(),
            from: typed_by.sequence,
        })
    }

    /// Whether the record at `sequence` was written before the typing record.
    pub(super) fn before(&self, sequence: i64) -> bool {
        sequence < self.from
    }

    /// Each binding of `earlier` that a slot of the version carries, as that slot and the bound
    /// identity's reference, in order.
    pub(super) fn slots(&self, earlier: Vec<Applied>) -> Vec<(String, String)> {
        read_names(&self.untyped, &self.version, earlier)
            .into_iter()
            .filter_map(|record| match record.payload {
                Payload::Binding {
                    slot,
                    identity,
                    role: None,
                    ..
                } => Some((slot, identity.reference())),
                _ => None,
            })
            .collect()
    }
}

fn without_typing(records: Vec<Applied>) -> Vec<Applied> {
    records
        .into_iter()
        .filter(|record| !matches!(record.payload, Payload::Typing { .. }))
        .collect()
}

/// `records` with each record before the typing record at `from` in the names of `version` as an
/// operation opened with no type reads them.
fn earlier_named(
    loaded: &Loaded,
    version: &OperationType,
    from: i64,
    records: Vec<Applied>,
) -> Vec<Applied> {
    let untyped = Target::Untyped {
        operation_id: loaded.operation_id.clone(),
        namespace: loaded.namespace.clone(),
    };
    rename_where(
        records,
        |record| record.sequence < from,
        |earlier| read_names(&untyped, version, earlier),
    )
}

/// `records` with the ones `pick` selects replaced by what `rename` makes of them, read together
/// and in order, each left in its place.
fn rename_where(
    records: Vec<Applied>,
    pick: impl Fn(&Applied) -> bool,
    rename: impl FnOnce(Vec<Applied>) -> Vec<Applied>,
) -> Vec<Applied> {
    type Indexed = Vec<(usize, Applied)>;
    let (picked, kept): (Indexed, Indexed) = records
        .into_iter()
        .enumerate()
        .partition(|(_, record)| pick(record));
    let (places, picked): (Vec<usize>, Vec<Applied>) = picked.into_iter().unzip();
    let mut all: Vec<(usize, Applied)> =
        places.into_iter().zip(rename(picked)).chain(kept).collect();
    all.sort_by_key(|(place, _)| *place);
    all.into_iter().map(|(_, record)| record).collect()
}
