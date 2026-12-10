//! Reads of an operation opened with no type and typed afterwards by a typing record (ADR-222
//! A15.9). The records written before the typing record are not rewritten: each read places
//! them on the bound version, computed and not written, as a variant is (A5.2).

use std::collections::HashMap;

use super::proposing::read_names;
use super::record_items::{prepare, Prepared};
use super::{
    place_act, Applied, Loaded, OperationType, Params, Payload, Placement, Refusal, RuntimeError,
    Target,
};

/// The records a frontier or a check reads on an operation typed by a typing record: the typing
/// record left out, and each record before it read against the bound version. A binding takes the
/// version's slot that carries its role and qualifier, and one that no slot carries is left out.
/// An observation is kept when its word is a status word of the version, without the records it
/// sent back. An act is placed by A3.6's fit rule on the records read before it, and is left out
/// when it fits no step or only steps an activate rule conditions: it is history, and `conform`
/// lists it. The records read before an act are those written before it, in the order they were
/// written, as a write places an act on the records already held: a record written after the
/// typing record is none of them, however early it was observed. Facts, documents and goals are
/// kept as recorded. An operation opened with a type reads its records as they are.
pub(super) fn typed_view(loaded: &Loaded, records: Vec<Applied>) -> Result<Vec<Applied>, String> {
    let Some(typed_by) = &loaded.typed_by else {
        return Ok(records);
    };
    let from = typed_by.sequence;
    let records = earlier_named_in_order(loaded, from, without_typing(records));
    let mut slots: Vec<Option<Applied>> = records.into_iter().map(Some).collect();
    let mut earlier: Vec<(i64, usize)> = slots
        .iter()
        .enumerate()
        .filter_map(|(index, record)| {
            let sequence = record.as_ref()?.sequence;
            (sequence <= from).then_some((sequence, index))
        })
        .collect();
    earlier.sort_unstable();
    // Each earlier record read is kept with its place in the read; the records after the typing
    // record keep theirs.
    let mut written: Vec<Applied> = Vec::with_capacity(earlier.len());
    let mut places = Vec::with_capacity(earlier.len());
    for (_, index) in earlier {
        let Some(mut record) = slots[index].take() else {
            continue;
        };
        if read_earlier(loaded, &written, &mut record)? {
            places.push(index);
            written.push(record);
        }
    }
    for (index, record) in places.into_iter().zip(written) {
        slots[index] = Some(record);
    }
    Ok(slots.into_iter().flatten().collect())
}

/// One record written before the typing record, read against the bound version on `written`, the
/// earlier records already read in the order they were written. False when it is left out.
fn read_earlier(
    loaded: &Loaded,
    written: &[Applied],
    record: &mut Applied,
) -> Result<bool, String> {
    match &mut record.payload {
        Payload::Binding { role: Some(_), .. } => return Ok(false),
        Payload::Observation { word, about, .. } => {
            if !loaded
                .definition
                .status_words
                .iter()
                .any(|held| held == word)
            {
                return Ok(false);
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
                return Ok(false);
            };
            match place_act(&loaded.definition, &loaded.step_types, written, placed)? {
                Placement::On(on) => {
                    *steps = on;
                    *document = None;
                    *document_type = None;
                }
                Placement::Ambiguous(_) | Placement::Unplaced => return Ok(false),
            }
        }
        _ => {}
    }
    Ok(true)
}

/// A typing item given to an operation that is typed already (A15.9). The retry of the typing
/// record the operation holds is read from that record and not looked up again, so the write
/// replays it whatever a lookup of the version would answer now; a retry naming another type,
/// version or namespace is another item under that key. Any other typing item is returned as
/// given, and `check_item` refuses it as operation_typed before anything is looked up.
pub(super) fn retried_typing(
    params: &Params,
    loaded: &Loaded,
    item: Prepared,
) -> Result<Prepared, RuntimeError> {
    let Some(typed_by) = &loaded.typed_by else {
        return Ok(item);
    };
    let Payload::Typing {
        namespace,
        type_id,
        version,
        ..
    } = &item.payload
    else {
        return Ok(item);
    };
    if typed_by.key != item.key {
        return Ok(item);
    }
    if *type_id != loaded.definition.id
        || *version != loaded.definition.version
        || (!namespace.is_empty() && *namespace != loaded.type_namespace)
    {
        return Err(params.refused(Refusal::new(
            "caller_key_conflict",
            format!("key {} already records a different item", item.key),
        )));
    }
    let payload = Payload::Typing {
        namespace: loaded.type_namespace.clone(),
        type_id: type_id.clone(),
        version: *version,
        digest: loaded.type_digest.clone(),
    };
    prepare(params, payload, item.key, item.observed_at_us, item.change)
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
) -> Result<Vec<Applied>, String> {
    let records = without_typing(records);
    let typed = match target {
        Target::Typed(loaded) => loaded
            .typed_by
            .as_ref()
            .map(|typed_by| (loaded, typed_by.sequence)),
        Target::Untyped { .. } => None,
    };
    let Some((loaded, from)) = typed else {
        return Ok(if pinned {
            records
        } else {
            read_names(target, version, records)
        });
    };
    // On the bound version an earlier act is placed on the records written before it, as the
    // frontier places it (A27.2); against another version the earlier records are named together
    // (A26.2).
    if pinned {
        return earlier_placed(loaded, from, records);
    }
    let records = earlier_named(loaded, version, from, records);
    Ok(rename_where(
        records,
        |record| record.sequence > from,
        |later| read_names(target, version, later),
    ))
}

/// What `conform` reads before the typing record on the bound version: each act as `typed_view`
/// places it, on the earlier records already read in the order they were written, so the variant
/// that places it is the one those records select (A27.2). An act `typed_view` leaves out is kept
/// with no step, and `conform` lists it as unplaced; any other record it leaves out is kept as
/// named.
fn earlier_placed(
    loaded: &Loaded,
    from: i64,
    records: Vec<Applied>,
) -> Result<Vec<Applied>, String> {
    let mut records = earlier_named_in_order(loaded, from, records);
    let mut earlier: Vec<(i64, usize)> = records
        .iter()
        .enumerate()
        .filter(|(_, record)| record.sequence < from)
        .map(|(index, record)| (record.sequence, index))
        .collect();
    earlier.sort_unstable();
    let mut written: Vec<Applied> = Vec::with_capacity(earlier.len());
    for (_, index) in earlier {
        let mut read = copy(&records[index]);
        if read_earlier(loaded, &written, &mut read)? {
            if matches!(read.payload, Payload::Act { .. }) {
                records[index] = copy(&read);
            }
            written.push(read);
        } else if let Payload::Act {
            step,
            steps,
            placed,
            ..
        } = &mut records[index].payload
        {
            *step = None;
            steps.clear();
            *placed = None;
        }
    }
    Ok(records)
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

/// `records` with each record before the typing record at `from` in the names of the bound version,
/// as `earlier_named` gives them, except that an act takes its slot from the bindings written
/// before it alone (A27.2): a binding written after an act does not change where the act fits.
fn earlier_named_in_order(loaded: &Loaded, from: i64, records: Vec<Applied>) -> Vec<Applied> {
    let untyped = Target::Untyped {
        operation_id: loaded.operation_id.clone(),
        namespace: loaded.namespace.clone(),
    };
    let version = &loaded.definition;
    rename_where(
        records,
        |record| record.sequence < from,
        |earlier| {
            let bindings: Vec<Applied> = earlier
                .iter()
                .filter(|record| matches!(record.payload, Payload::Binding { .. }))
                .map(copy)
                .collect();
            earlier
                .into_iter()
                .filter_map(|record| {
                    let sequence = record.sequence;
                    let mut read: Vec<Applied> = match &record.payload {
                        Payload::Act { .. } => bindings
                            .iter()
                            .filter(|binding| binding.sequence < sequence)
                            .map(copy)
                            .collect(),
                        _ => Vec::new(),
                    };
                    read.push(record);
                    read_names(&untyped, version, read)
                        .into_iter()
                        .find(|named| named.sequence == sequence)
                })
                .collect()
        },
    )
}

fn copy(record: &Applied) -> Applied {
    Applied {
        sequence: record.sequence,
        observed_us: record.observed_us,
        key: record.key.clone(),
        recorded_by: record.recorded_by.clone(),
        payload: record.payload.clone(),
    }
}

/// `records` with the ones `pick` selects replaced by what `rename` makes of them, read together
/// and in order, each left in its place. `rename` may leave records out: each record it returns
/// goes back to the place its sequence held, so a record left out moves no other.
fn rename_where(
    records: Vec<Applied>,
    pick: impl Fn(&Applied) -> bool,
    rename: impl FnOnce(Vec<Applied>) -> Vec<Applied>,
) -> Vec<Applied> {
    let mut places = HashMap::new();
    let mut picked = Vec::new();
    let mut all: Vec<(usize, Applied)> = Vec::with_capacity(records.len());
    for (place, record) in records.into_iter().enumerate() {
        if pick(&record) {
            places.insert(record.sequence, place);
            picked.push(record);
        } else {
            all.push((place, record));
        }
    }
    all.extend(
        rename(picked)
            .into_iter()
            .filter_map(|record| places.get(&record.sequence).map(|place| (*place, record))),
    );
    all.sort_by_key(|(place, _)| *place);
    all.into_iter().map(|(_, record)| record).collect()
}

#[cfg(test)]
mod tests {
    use super::{rename_where, Applied, Payload};

    fn goal(sequence: i64, key: &str) -> Applied {
        Applied {
            sequence,
            observed_us: 0,
            key: key.to_owned(),
            recorded_by: None,
            payload: Payload::Goal {
                goal: key.to_owned(),
            },
        }
    }

    // A record the rename leaves out takes no other record's place: each record it keeps
    // returns to its own, past a record it did not pick.
    #[test]
    fn a_record_left_out_moves_no_other_record() {
        let records = vec![goal(1, "left-out"), goal(5, "later"), goal(3, "kept")];
        let read = rename_where(
            records,
            |record| record.sequence < 4,
            |picked| {
                picked
                    .into_iter()
                    .filter(|record| record.key != "left-out")
                    .collect()
            },
        );
        let keys: Vec<&str> = read.iter().map(|record| record.key.as_str()).collect();
        assert_eq!(keys, ["later", "kept"]);
    }
}
