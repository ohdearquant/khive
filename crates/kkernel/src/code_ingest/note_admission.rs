use anyhow::Result;
use khive_runtime::{
    secret_gate, NoteCandidateContext, NoteCandidateOrigin, NoteCandidatePrepared, RuntimeError,
};
use khive_storage::Note;

pub(super) fn prepare_ingest_note(note: &Note, record: &str) -> Result<NoteCandidatePrepared> {
    // Raw reserved input keeps the CLI's existing field-first refusal order.
    // It cannot become an admitted candidate, even when a field matches a manifest.
    if let Err(reserved) =
        secret_gate::reject_reserved_secret_gate_property(note.properties.as_ref())
    {
        secret_gate::check_note_fields_at(
            &note.content,
            note.name.as_deref(),
            note.properties.as_ref(),
            record,
        )
        .map_err(|error| anyhow::anyhow!("{error}"))?;
        return Err(anyhow::anyhow!("{reserved}"));
    }
    NoteCandidateContext::new(&note.namespace, NoteCandidateOrigin::CodeFindingsIngest)
        .prepare(note.clone())
        .map_err(|error| {
            let error = match error {
                RuntimeError::SecretDetected(mut matched) => {
                    if let Some(field) = matched
                        .location
                        .as_deref()
                        .and_then(|location| location.strip_prefix("note."))
                    {
                        matched.location = Some(format!("{record}.{field}"));
                    }
                    RuntimeError::SecretDetected(matched)
                }
                other => other,
            };
            anyhow::anyhow!("{error}")
        })
}
