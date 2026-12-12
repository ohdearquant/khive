use serde::{Deserialize, Serialize};
use uuid::Uuid;

// Neither these fields nor their formatting/serialization are public.
#[derive(Serialize, Deserialize)]
pub(super) struct State {
    pub partitions: Vec<Partition>,
    pub active: Option<Active>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Partition {
    pub after: Option<Uuid>,
    pub done: bool,
    pub head: Option<Source>,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Source {
    Carrier {
        id: Uuid,
        version: i64,
        reference: Option<String>,
    },
    Edge {
        id: Uuid,
        source: Uuid,
        target: Uuid,
        remote: bool,
    },
}

#[derive(Serialize, Deserialize)]
pub(super) enum Active {
    Prefix {
        partition: usize,
        id: Uuid,
        version: i64,
        reference: String,
        after: Option<Uuid>,
    },
    Edge {
        partition: usize,
        source: Source,
    },
}

impl Source {
    pub fn id(&self) -> Uuid {
        match self {
            Self::Carrier { id, .. } | Self::Edge { id, .. } => *id,
        }
    }

    fn valid(&self, partition: usize) -> bool {
        match self {
            Self::Carrier { reference, .. } => {
                partition.is_multiple_of(2)
                    && reference
                        .as_ref()
                        .is_none_or(|value| reference_range(value).is_some())
            }
            Self::Edge { .. } => !partition.is_multiple_of(2),
        }
    }
}

impl State {
    pub fn new(namespaces: usize) -> Self {
        Self {
            partitions: (0..namespaces * 2).map(|_| Partition::default()).collect(),
            active: None,
        }
    }

    pub fn valid(&self, namespaces: usize) -> bool {
        if self.partitions.len() != namespaces.saturating_mul(2) {
            return false;
        }
        if !self.partitions.iter().enumerate().all(|(index, part)| {
            part.head.as_ref().is_none_or(|head| {
                !part.done && part.after.is_none_or(|after| head.id() > after) && head.valid(index)
            })
        }) {
            return false;
        }
        match &self.active {
            None => true,
            Some(Active::Prefix {
                partition,
                id,
                reference,
                ..
            }) => {
                partition.is_multiple_of(2)
                    && reference_range(reference).is_some()
                    && self
                        .partitions
                        .get(*partition)
                        .is_some_and(|part| part.after == Some(*id) && part.head.is_none())
            }
            Some(Active::Edge { partition, source }) => {
                source.valid(*partition)
                    && self
                        .partitions
                        .get(*partition)
                        .is_some_and(|part| part.after == Some(source.id()) && part.head.is_none())
            }
        }
    }
}

/// Same complete UUID / literal lowercase prefix grammar as recall and the
/// existing restore preimage check. Prefixes never normalize UUID spelling.
pub(super) fn reference_range(reference: &str) -> Option<(String, String)> {
    crate::supersede_reference::SupersedeReference::parse(reference)
        .map(crate::supersede_reference::SupersedeReference::range)
}
