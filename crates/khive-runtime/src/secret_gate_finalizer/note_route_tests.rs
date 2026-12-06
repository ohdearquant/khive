//! Real constructors and guarded storage, using only non-deployable manifests.

use khive_gate::ActorRef;
use khive_storage::{Event, EventFilter, Note, PageRequest, SqlStatement, SqlValue};
use khive_types::{EventKind, Namespace};
use serde_json::{json, Value};
use uuid::Uuid;

use super::entity_admission::fixture;
use super::faults;
use super::manifest::fixture::TestOnlyManifestFixture;
use super::manifest::{digest_to_hex, scoped_digest, RuntimeFieldScope};
use super::matrix::{generated_wired_acceptance_matrix, MatrixCaseKind};
use super::outcome::{FailureClass, FinalizerOutcome};
use crate::{
    KhiveRuntime, NamespaceToken, NoteCandidateAdmission, NoteCandidateContext,
    NoteCandidateMutation, NoteCandidateOrigin, NoteWriteOptions, RuntimeConfig, RuntimeResult,
};

struct Fixture {
    runtime: KhiveRuntime,
    token: NamespaceToken,
    value: String,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let namespace = Namespace::parse(&format!("note-manifest-{}", Uuid::new_v4())).unwrap();
        let runtime = KhiveRuntime::new_for_test(RuntimeConfig {
            db_path: Some(directory.path().join("notes.db")),
            default_namespace: namespace.clone(),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let token = NamespaceToken::mint_authorized(namespace, ActorRef::new("agent", "fixture"));
        let _ = runtime.notes(&token).unwrap();
        let _ = runtime.text(&token).unwrap();
        let _ = runtime.events(&token).unwrap();
        Self {
            runtime,
            token,
            value: TestOnlyManifestFixture::new().exact_value().into(),
            _directory: directory,
        }
    }

    fn ns(&self) -> &str {
        self.token.namespace().as_str()
    }
    fn install(&self, scope: RuntimeFieldScope) -> impl Drop {
        fixture::install(
            self.ns(),
            TestOnlyManifestFixture::for_scope(scope).snapshot(),
        )
    }
    async fn clean(&self) -> Note {
        self.runtime
            .create_note(
                &self.token,
                "observation",
                None,
                "clean baseline",
                None,
                None,
                vec![],
            )
            .await
            .unwrap()
    }
    async fn stored(&self, id: Uuid) -> Option<Note> {
        self.runtime
            .notes(&self.token)
            .unwrap()
            .get_note(id)
            .await
            .unwrap()
    }
    async fn count(&self, table: &str) -> u64 {
        self.runtime
            .sql()
            .reader()
            .await
            .unwrap()
            .count(SqlStatement::new(
                format!("SELECT COUNT(*) FROM {table} WHERE namespace=?1"),
                vec![SqlValue::Text(self.ns().into())],
            ))
            .await
            .unwrap()
    }
    async fn audits(&self, outcome: &str) -> Vec<Event> {
        self.runtime
            .events(&self.token)
            .unwrap()
            .query_events(
                EventFilter {
                    kinds: vec![EventKind::Audit],
                    ..Default::default()
                }
                .payload_eq(
                    "$.mechanism",
                    SqlValue::Text("content-sha256-manifest-v1".into()),
                )
                .payload_eq("$.outcome", SqlValue::Text(outcome.into())),
                PageRequest {
                    offset: 0,
                    limit: 100,
                },
            )
            .await
            .unwrap()
            .items
    }
    async fn write(
        &self,
        family: &str,
        content: &str,
        properties: Option<Value>,
        baseline: Option<Note>,
    ) -> RuntimeResult<Note> {
        match family {
            "note.create" => self
                .runtime
                .create_note_with_options(
                    &self.token,
                    "observation",
                    None,
                    content,
                    None,
                    None,
                    None,
                    properties,
                    vec![],
                    None,
                    NoteWriteOptions::default(),
                )
                .await
                .map(|(note, _)| note),
            "note.update" => {
                let baseline = baseline.expect("update baseline");
                let mut note = baseline.clone();
                note.content = content.into();
                note.properties = properties;
                note.updated_at += 1;
                let prepared =
                    NoteCandidateContext::new(self.ns(), NoteCandidateOrigin::CodeIngest)
                        .prepare(note)?;
                match self
                    .runtime
                    .try_commit_manifest_note_candidate(
                        &self.token,
                        prepared,
                        NoteCandidateMutation::ReplaceIfUnchanged { expected: baseline },
                    )
                    .await?
                {
                    NoteCandidateAdmission::Committed(note) => Ok(note),
                    other => panic!("expected committed update, got {other:?}"),
                }
            }
            "note.atomic_message" => crate::atomic_message::create_notes_atomic_with_report(
                &self.runtime,
                vec![crate::AtomicNoteSpec {
                    token: &self.token,
                    id: None,
                    kind: "observation",
                    name: None,
                    content,
                    properties,
                }],
            )
            .await
            .map(|(mut notes, _)| notes.remove(0)),
            other => panic!("unexpected note family {other}"),
        }
    }
}

fn rows(case: MatrixCaseKind) -> impl Iterator<Item = super::matrix::MatrixRow> {
    generated_wired_acceptance_matrix()
        .into_iter()
        .filter(move |row| row.entry_point.id.starts_with("note.") && row.case == case)
}

#[tokio::test]
async fn declared_note_constructors_persist_stamp_and_one_exact_audit() {
    for row in rows(MatrixCaseKind::FixtureMatch) {
        let f = Fixture::new();
        let baseline = if row.entry_point.id == "note.update" {
            Some(f.clean().await)
        } else {
            None
        };
        let _manifest = f.install(RuntimeFieldScope::RecordContent);
        let note = f
            .write(
                row.entry_point.id,
                &f.value,
                Some(json!({"purpose":"fixture"})),
                baseline.clone(),
            )
            .await
            .unwrap();
        assert_eq!(f.stored(note.id).await.as_ref(), Some(&note));
        assert_eq!(
            note.properties.as_ref().unwrap()[crate::secret_gate::RESERVED_SECRET_GATE_KEY],
            "exempted:content-sha256-manifest-v1"
        );
        assert_eq!(note.version, baseline.map_or(1, |old| old.version + 1));
        assert_eq!(f.count("fts_notes").await, 1);
        assert_eq!(f.count("fts_notes_rowids").await, 1);
        let audits = f.audits("exempted").await;
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].payload["record_id"], note.id.to_string());
        assert_eq!(audits[0].payload["entry_point"], row.entry_point.id);
        assert_eq!(
            audits[0].payload["digest_sha256"],
            digest_to_hex(&scoped_digest(RuntimeFieldScope::RecordContent, &f.value))
        );
        assert_eq!(audits[0].payload["namespace"], f.ns());
    }
}

#[tokio::test]
async fn note_constructor_negative_matrix_preserves_rows_and_indexes() {
    for case in [
        MatrixCaseKind::LegacyScannerBehavior,
        MatrixCaseKind::OneByteMiss,
        MatrixCaseKind::WrongScopeMiss,
        MatrixCaseKind::ReservedKeyMutation,
    ] {
        for row in rows(case) {
            let f = Fixture::new();
            let baseline = if row.entry_point.id == "note.update" {
                Some(f.clean().await)
            } else {
                None
            };
            let _manifest = match case {
                MatrixCaseKind::LegacyScannerBehavior => None,
                MatrixCaseKind::WrongScopeMiss => {
                    Some(f.install(RuntimeFieldScope::NameDescription))
                }
                _ => Some(f.install(RuntimeFieldScope::RecordContent)),
            };
            let content = if case == MatrixCaseKind::OneByteMiss {
                format!("{}x", f.value)
            } else {
                f.value.clone()
            };
            let properties = (case == MatrixCaseKind::ReservedKeyMutation).then(|| json!({(crate::secret_gate::RESERVED_SECRET_GATE_KEY): "exempted:content-sha256-manifest-v1"}));
            assert!(
                f.write(row.entry_point.id, &content, properties, baseline.clone())
                    .await
                    .is_err(),
                "{row:?}"
            );
            let expected = u64::from(baseline.is_some());
            assert_eq!(f.count("notes").await, expected);
            assert_eq!(f.count("fts_notes").await, expected);
            assert_eq!(f.count("fts_notes_rowids").await, expected);
            if let Some(original) = baseline {
                assert_eq!(f.stored(original.id).await, Some(original));
            }
            assert!(f.audits("exempted").await.is_empty());
        }
    }
}

#[tokio::test]
async fn note_constructor_fault_matrix_rolls_back_and_reports_audit_loss() {
    for case in [
        MatrixCaseKind::RecordWriteFailure,
        MatrixCaseKind::StampFailure,
        MatrixCaseKind::SuccessAuditFailure,
        MatrixCaseKind::SecondOrderFailureAuditFailure,
    ] {
        for row in rows(case) {
            let f = Fixture::new();
            let baseline = if row.entry_point.id == "note.update" {
                Some(f.clean().await)
            } else {
                None
            };
            let _manifest = f.install(RuntimeFieldScope::RecordContent);
            let _failure = match case {
                MatrixCaseKind::RecordWriteFailure => faults::arm_record_write_fail(f.ns()),
                MatrixCaseKind::StampFailure => faults::arm_stamp_fail(f.ns()),
                _ => faults::arm_success_audit_fail(f.ns()),
            };
            let second = case == MatrixCaseKind::SecondOrderFailureAuditFailure;
            let _audit_failure = second.then(|| faults::arm_failure_audit_fail(f.ns()));
            assert!(f
                .write(row.entry_point.id, &f.value, None, baseline.clone())
                .await
                .is_err());
            let expected = u64::from(baseline.is_some());
            assert_eq!(f.count("notes").await, expected);
            assert_eq!(f.count("fts_notes").await, expected);
            assert_eq!(f.count("fts_notes_rowids").await, expected);
            if let Some(original) = baseline {
                assert_eq!(f.stored(original.id).await, Some(original));
            }
            assert!(f.audits("exempted").await.is_empty());
            let outcomes = fixture::outcomes(f.ns());
            assert_eq!(outcomes.len(), 1);
            let class = match (&outcomes[0], case) {
                (FinalizerOutcome::RecordWriteFailed(_), MatrixCaseKind::RecordWriteFailure) => {
                    FailureClass::RecordWrite
                }
                (FinalizerOutcome::StampFailed(_), MatrixCaseKind::StampFailure) => {
                    FailureClass::Stamp
                }
                (
                    FinalizerOutcome::AuditFailed(_),
                    MatrixCaseKind::SuccessAuditFailure
                    | MatrixCaseKind::SecondOrderFailureAuditFailure,
                ) => FailureClass::SuccessAudit,
                unexpected => panic!("wrong finalization outcome {unexpected:?}"),
            };
            let gaps = fixture::audit_gaps(f.ns());
            assert_eq!(gaps.len(), usize::from(second));
            if second {
                assert_eq!(gaps[0].failure_class, class);
                let serialized = format!("{:?}", gaps[0]);
                assert!(!serialized.contains(&f.value));
                assert!(!serialized.contains("digest_sha256"));
            } else {
                let outcome = match class {
                    FailureClass::RecordWrite => "record-write-failed",
                    FailureClass::Stamp => "stamp-failed",
                    FailureClass::SuccessAudit => "audit-failed",
                };
                assert_eq!(f.audits(outcome).await.len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn note_candidate_snapshot_survives_refresh_and_stale_update_refuses() {
    let f = Fixture::new();
    let original = f.clean().await;
    let manifest = f.install(RuntimeFieldScope::RecordContent);
    let context = NoteCandidateContext::new(f.ns(), NoteCandidateOrigin::CodeIngest);
    let mut candidate = original.clone();
    candidate.content = f.value.clone();
    candidate.updated_at += 1;
    let prepared = context.clone().prepare(candidate.clone()).unwrap();
    drop(manifest);
    let result = f
        .runtime
        .try_commit_manifest_note_candidate(
            &f.token,
            prepared,
            NoteCandidateMutation::ReplaceIfUnchanged {
                expected: original.clone(),
            },
        )
        .await
        .unwrap();
    let NoteCandidateAdmission::Committed(committed) = result else {
        panic!("captured snapshot lost");
    };
    assert!(
        NoteCandidateContext::new(f.ns(), NoteCandidateOrigin::CodeIngest)
            .prepare(candidate.clone())
            .is_err()
    );
    let events_before_stale = f.count("events").await;
    let stale = context.prepare(candidate).unwrap();
    assert!(matches!(
        f.runtime
            .try_commit_manifest_note_candidate(
                &f.token,
                stale,
                NoteCandidateMutation::ReplaceIfUnchanged { expected: original }
            )
            .await
            .unwrap(),
        NoteCandidateAdmission::Conflict
    ));
    assert_eq!(f.stored(committed.id).await, Some(committed));
    assert_eq!(f.audits("exempted").await.len(), 1);
    assert_eq!(f.count("events").await, events_before_stale);
}

#[tokio::test]
async fn prepared_note_create_and_message_keep_their_captured_snapshot() {
    for family in ["note.create", "note.atomic_message"] {
        let f = Fixture::new();
        let manifest = f.install(RuntimeFieldScope::RecordContent);
        let entry = if family == "note.create" {
            super::note_admission::NoteEntryPoint::Create
        } else {
            super::note_admission::NoteEntryPoint::AtomicMessage
        };
        let prepared = crate::atomic_message::prepare_atomic_notes_admitted(
            &f.runtime,
            vec![crate::AtomicNoteSpec {
                token: &f.token,
                id: None,
                kind: "observation",
                name: None,
                content: &f.value,
                properties: None,
            }],
            Default::default(),
            entry,
        )
        .await
        .unwrap();
        let id = prepared.notes[0].id;
        drop(manifest);
        assert!(matches!(
            crate::run_atomic_unit(f.runtime.sql().as_ref(), prepared.plans)
                .await
                .unwrap(),
            crate::AtomicRunOutcome::Committed { .. }
        ));
        assert!(f.stored(id).await.is_some());
        assert_eq!(f.audits("exempted").await[0].payload["entry_point"], family);
    }
}

#[tokio::test]
async fn curation_proposals_stream_preparation_and_keyed_create_remain_reservation_only() {
    let f = Fixture::new();
    let original = f.clean().await;
    let _manifest = f.install(RuntimeFieldScope::RecordContent);
    assert!(f
        .runtime
        .update_note_from_snapshot_with_embedding_report(
            &f.token,
            original.clone(),
            crate::curation::NotePatch::new(None, Some(f.value.clone()), None, None, None)
        )
        .await
        .is_err());
    assert!(crate::atomic_prepare::prepare_add_note(
        &f.runtime,
        &f.token,
        &json!({"kind":"observation", "content": f.value})
    )
    .await
    .is_err());
    assert!(crate::atomic_message::prepare_atomic_note_requests(
        &f.runtime,
        vec![crate::atomic_message::AtomicNoteRequest {
            spec: crate::AtomicNoteSpec {
                token: &f.token,
                id: None,
                kind: "observation",
                name: None,
                content: &f.value,
                properties: None
            },
            options: Default::default(),
        }]
    )
    .await
    .is_err());
    assert!(f
        .runtime
        .create_note_with_options(
            &f.token,
            "observation",
            None,
            &f.value,
            None,
            None,
            None,
            None,
            vec![],
            None,
            NoteWriteOptions {
                key: Some("retry-key".into()),
                ..Default::default()
            }
        )
        .await
        .is_err());
    assert_eq!(f.stored(original.id).await, Some(original));
    assert_eq!(f.count("notes").await, 1);
    assert!(f.audits("exempted").await.is_empty());
}

#[tokio::test]
async fn direct_note_create_commits_and_duplicate_identity_refuses() {
    let f = Fixture::new();
    let _manifest = f.install(RuntimeFieldScope::RecordContent);
    let context = NoteCandidateContext::new(f.ns(), NoteCandidateOrigin::CodeFindingsIngest);
    let candidate = Note::new(f.ns(), "observation", &f.value);
    let prepared = context.clone().prepare(candidate.clone()).unwrap();
    let result = f
        .runtime
        .try_commit_manifest_note_candidate(
            &f.token,
            prepared,
            NoteCandidateMutation::CreateIfAbsent,
        )
        .await
        .unwrap();
    let NoteCandidateAdmission::Committed(committed) = result else {
        panic!("candidate did not commit");
    };
    assert_eq!(f.stored(committed.id).await, Some(committed.clone()));
    let events_before_replay = f.count("events").await;
    let replay = context.prepare(candidate).unwrap();
    assert!(matches!(
        f.runtime
            .try_commit_manifest_note_candidate(
                &f.token,
                replay,
                NoteCandidateMutation::CreateIfAbsent
            )
            .await
            .unwrap(),
        NoteCandidateAdmission::Conflict
    ));
    assert_eq!(f.stored(committed.id).await, Some(committed));
    let audit = f.audits("exempted").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].payload["canonical_verb"], "code.findings_ingest");
    assert_eq!(f.count("events").await, events_before_replay);
    assert_eq!(f.count("fts_notes").await, 1);
}

#[tokio::test]
async fn keyed_message_finalization_preserves_claim_replay_and_whole_unit_rollback() {
    let f = Fixture::new();
    let _manifest = f.install(RuntimeFieldScope::RecordContent);
    let specs = || {
        vec![
            crate::AtomicNoteSpec {
                token: &f.token,
                id: Some(Uuid::new_v4()),
                kind: "message",
                name: None,
                content: &f.value,
                properties: None,
            },
            crate::AtomicNoteSpec {
                token: &f.token,
                id: Some(Uuid::new_v4()),
                kind: "message",
                name: None,
                content: &f.value,
                properties: None,
            },
        ]
    };
    let first = crate::keyed_message::create_keyed_message_pair_with_extra_statements(
        &f.runtime,
        specs(),
        "outbound-key",
        &[],
        vec![],
    )
    .await
    .unwrap();
    let crate::keyed_message::KeyedMessageWrite::Created { notes, .. } = first else {
        panic!("new message pair");
    };
    assert_eq!(notes.len(), 2);
    for note in notes {
        assert_eq!(
            f.stored(note.id)
                .await
                .unwrap()
                .properties
                .as_ref()
                .unwrap()[crate::secret_gate::RESERVED_SECRET_GATE_KEY],
            "exempted:content-sha256-manifest-v1"
        );
    }
    assert!(matches!(
        crate::keyed_message::create_keyed_message_pair_with_extra_statements(
            &f.runtime,
            specs(),
            "outbound-key",
            &[],
            vec![],
        )
        .await
        .unwrap(),
        crate::keyed_message::KeyedMessageWrite::Existing(_)
    ));
    assert_eq!(f.count("notes").await, 2);
    assert_eq!(f.audits("exempted").await.len(), 2);
    let failure = crate::keyed_message::create_keyed_message_pair_with_extra_statements(
        &f.runtime,
        specs(),
        "another-key",
        &[],
        vec![SqlStatement::new(
            "INSERT INTO no_such_finalizer_table VALUES (1)",
            vec![],
        )],
    )
    .await;
    assert!(matches!(failure, Err(crate::RuntimeError::Storage(_))));
    assert_eq!(f.count("notes").await, 2);
    assert_eq!(f.count("fts_notes").await, 2);
    assert_eq!(f.count("fts_notes_rowids").await, 2);
    assert_eq!(f.audits("exempted").await.len(), 2);
}

#[tokio::test]
async fn note_admission_scans_derived_properties_and_refuses_other_secrets() {
    use crate::secret_gate::property_context::{AtomRole, PathSegment};
    let f = Fixture::new();
    let properties = json!({"evidence": f.value});
    let snapshot = TestOnlyManifestFixture::property_snapshot(
        &serde_json::to_string(&properties).unwrap(),
        &[(AtomRole::Value, vec![PathSegment::Key("evidence".into())])],
    )
    .unwrap();
    let _manifest = fixture::install(f.ns(), snapshot);
    let derived = properties.clone();
    f.runtime
        .install_note_write_validator(std::sync::Arc::new(move |_, _, _| {
            Ok(Some(derived.clone()))
        }));
    let note = f.write("note.create", "clean", None, None).await.unwrap();
    assert_eq!(note.properties.as_ref().unwrap()["evidence"], f.value);
    assert_eq!(f.audits("exempted").await.len(), 1);
    // A scoped property match cannot authorize a second secret in content.
    assert!(f.write("note.create", &f.value, None, None).await.is_err());
    f.runtime
        .install_note_write_validator(std::sync::Arc::new(|_, _, _| {
            Ok(Some(
                json!({"khive:secret_gate":"exempted:content-sha256-manifest-v1"}),
            ))
        }));
    assert!(f.write("note.create", "clean", None, None).await.is_err());
    assert_eq!(f.count("notes").await, 1);
    assert_eq!(f.audits("exempted").await.len(), 1);
}
