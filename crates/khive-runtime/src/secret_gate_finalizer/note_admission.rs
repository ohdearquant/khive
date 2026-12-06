//! Note constructor admission; production manifest snapshots remain empty.

use std::sync::Arc;

use khive_storage::Note;
use serde_json::Value;

use super::entity_admission::{observe, EXEMPTION_STAMP};
use super::manifest::{digest_to_hex, scoped_digest, ManifestSnapshot, RuntimeFieldScope};
use super::outcome::{FinalizerOutcome, ManifestFault};
use crate::secret_gate::property_context::PropertyContext;
use crate::{EventAttribution, NamespaceToken, RuntimeError, RuntimeResult};

#[derive(Debug, Clone, Copy)]
pub(crate) enum NoteEntryPoint {
    Create,
    Update,
    AtomicMessage,
    CodeIngest { updating: bool },
    CodeFindingsIngest { updating: bool },
}

impl NoteEntryPoint {
    pub(crate) fn family(self) -> &'static str {
        match self {
            Self::Create
            | Self::CodeIngest { updating: false }
            | Self::CodeFindingsIngest { updating: false } => "note.create",
            Self::Update
            | Self::CodeIngest { updating: true }
            | Self::CodeFindingsIngest { updating: true } => "note.update",
            Self::AtomicMessage => "note.atomic_message",
        }
    }

    pub(crate) fn verb(self) -> &'static str {
        match self {
            Self::Update => "update",
            Self::Create | Self::AtomicMessage => "create",
            Self::CodeIngest { .. } => "code.ingest",
            Self::CodeFindingsIngest { .. } => "code.findings_ingest",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct NoteAdmissionContext {
    namespace: String,
    snapshot: Arc<ManifestSnapshot>,
    pub(super) entry: NoteEntryPoint,
    record: String,
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedNoteExemption {
    pub(super) note: Note,
    pub(super) snapshot: Arc<ManifestSnapshot>,
    pub(super) entry: NoteEntryPoint,
    pub(super) attribution: EventAttribution,
    pub(super) digest_sha256: String,
    pub(super) field_scope: &'static str,
    pub(super) overridden_detector: String,
}

impl NoteAdmissionContext {
    pub(crate) fn capture(namespace: &str, entry: NoteEntryPoint, record: &str) -> Self {
        #[cfg(test)]
        let snapshot = super::entity_admission::fixture::snapshot(namespace);
        #[cfg(not(test))]
        let snapshot = ManifestSnapshot::empty();
        Self {
            namespace: namespace.into(),
            snapshot,
            entry,
            record: record.into(),
        }
    }

    pub(crate) fn check_fields(
        &self,
        content: Option<&str>,
        name: Option<&str>,
        properties: Option<&Value>,
    ) -> RuntimeResult<()> {
        self.scan_fields(content, name, properties).map(|_| ())
    }

    pub(crate) fn admit(
        self,
        token: &NamespaceToken,
        mut note: Note,
    ) -> RuntimeResult<(Note, Option<PreparedNoteExemption>)> {
        if note.namespace != self.namespace {
            return Err(RuntimeError::InvalidInput(
                "note candidate namespace changed after admission preflight".into(),
            ));
        }
        if let Some(fault) = super::faults::consume_manifest_invalid(&self.namespace) {
            observe(&self.namespace, FinalizerOutcome::ManifestInvalid(fault));
            return Err(RuntimeError::InvalidInput(
                "secret-gate manifest invalid".into(),
            ));
        }
        let matched = self.scan_fields(
            Some(&note.content),
            note.name.as_deref(),
            note.properties.as_ref(),
        )?;
        let Some((scope, digest_sha256, overridden_detector)) = matched else {
            return Ok((note, None));
        };
        let properties = note.properties.get_or_insert_with(|| serde_json::json!({}));
        let properties = properties.as_object_mut().ok_or_else(|| {
            RuntimeError::InvalidInput("manifest-exempt note properties must be an object".into())
        })?;
        properties.insert(
            crate::secret_gate::RESERVED_SECRET_GATE_KEY.into(),
            EXEMPTION_STAMP.into(),
        );
        let record_token = token.with_namespace(
            crate::Namespace::parse(&note.namespace)
                .map_err(|_| RuntimeError::InvalidInput("invalid note namespace".into()))?,
        );
        let prepared = PreparedNoteExemption {
            note: note.clone(),
            snapshot: self.snapshot,
            entry: self.entry,
            attribution: EventAttribution::from_token(&record_token),
            digest_sha256,
            field_scope: match scope {
                RuntimeFieldScope::RecordContent => "record-content",
                RuntimeFieldScope::NameDescription => "name-description",
                RuntimeFieldScope::JsonProperties => "json-properties",
                RuntimeFieldScope::JsonPropertiesContextV2 => "json-properties-context-v2",
                RuntimeFieldScope::Tags => "tags",
                RuntimeFieldScope::CodeSource => "code-source",
            },
            overridden_detector,
        };
        Ok((note, Some(prepared)))
    }

    fn scan_fields(
        &self,
        content: Option<&str>,
        name: Option<&str>,
        properties: Option<&Value>,
    ) -> RuntimeResult<Option<CandidateMatch>> {
        crate::secret_gate::reject_reserved_secret_gate_property(properties)?;
        let mut found = None;
        if let Some(content) = content {
            self.scan_scalar(
                RuntimeFieldScope::RecordContent,
                content,
                "content",
                &mut found,
            )?;
        }
        if let Some(name) = name {
            self.scan_scalar(RuntimeFieldScope::NameDescription, name, "name", &mut found)?;
        }
        if let Some(properties) = properties {
            if self.snapshot.is_empty() {
                crate::secret_gate::check_json_at(properties, &self.record, "properties")?;
            } else {
                let properties = PropertyContext::new(properties)?;
                for scanned in properties.scan_atoms()? {
                    let scanned = scanned?;
                    if let Some(meta) = self.snapshot.lookup_property(scanned.atom) {
                        self.add_match(
                            &mut found,
                            RuntimeFieldScope::JsonPropertiesContextV2,
                            digest_to_hex(scanned.atom.digest()),
                            &meta.overridden_detector,
                        )?;
                    } else if let Some(matched) = scanned.matches.into_iter().next() {
                        return crate::secret_gate::locate(
                            Err(RuntimeError::SecretDetected(matched)),
                            &self.record,
                            "properties",
                        );
                    }
                }
            }
        }
        Ok(found)
    }

    fn scan_scalar(
        &self,
        scope: RuntimeFieldScope,
        value: &str,
        field: &str,
        found: &mut Option<CandidateMatch>,
    ) -> RuntimeResult<()> {
        if let Some(meta) = self.snapshot.lookup(scope, value) {
            self.add_match(
                found,
                scope,
                digest_to_hex(&scoped_digest(scope, value)),
                &meta.overridden_detector,
            )
        } else {
            crate::secret_gate::check_at(value, &self.record, field)
        }
    }

    fn add_match(
        &self,
        found: &mut Option<CandidateMatch>,
        scope: RuntimeFieldScope,
        digest: String,
        detector: &str,
    ) -> RuntimeResult<()> {
        if found
            .as_ref()
            .is_some_and(|(old_scope, old_digest, _)| *old_scope != scope || *old_digest != digest)
        {
            observe(
                &self.namespace,
                FinalizerOutcome::ManifestInvalid(ManifestFault::MultipleMatches),
            );
            return Err(RuntimeError::InvalidInput(
                "secret-gate manifest has multiple candidate matches".into(),
            ));
        }
        *found = Some((scope, digest, detector.into()));
        Ok(())
    }
}

type CandidateMatch = (RuntimeFieldScope, String, String);
