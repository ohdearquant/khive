//! The reference spellings honored by memory recall and restore/census reads.

use uuid::Uuid;

pub(crate) enum SupersedeReference {
    Exact(Uuid),
    Prefix { start: String, end: String },
}

impl SupersedeReference {
    pub(crate) fn parse(reference: &str) -> Option<Self> {
        if let Ok(id) = reference.parse::<Uuid>() {
            Some(Self::Exact(id))
        } else if (8..=36).contains(&reference.len())
            && reference
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f' | b'-'))
        {
            // Prefixes compare with stored dashed UUIDs without normalizing.
            let (prefix, last) = reference.split_at(reference.len() - 1);
            let end = format!("{prefix}{}", char::from(last.as_bytes()[0] + 1));
            Some(Self::Prefix {
                start: reference.to_owned(),
                end,
            })
        } else {
            None
        }
    }

    pub(crate) fn range(self) -> (String, String) {
        match self {
            Self::Exact(id) => {
                let start = id.to_string();
                let (prefix, last) = start.split_at(start.len() - 1);
                let end = format!("{prefix}{}", char::from(last.as_bytes()[0] + 1));
                (start, end)
            }
            Self::Prefix { start, end } => (start, end),
        }
    }
}
