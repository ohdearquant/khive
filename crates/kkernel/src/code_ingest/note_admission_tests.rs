use super::*;
use khive_runtime::RuntimeConfig;

struct Fixture {
    runtime: KhiveRuntime,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: Some(directory.path().join("notes.db")),
            events_split: None,
            wal_ceiling_bytes: 0,
            wal_ceiling_configured_bytes: 0,
            wal_ceiling_env_raw: None,
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        Self {
            runtime,
            _directory: directory,
        }
    }

    fn token(&self, namespace: &str) -> NamespaceToken {
        self.runtime
            .authorize(Namespace::parse(namespace).unwrap())
            .unwrap()
    }
}

#[tokio::test]
async fn prepared_note_preserves_exact_payload_and_preflight_snapshot() {
    if crate::test_process::run_in_child() {
        return;
    }
    let fixture = Fixture::new();
    let token = fixture.token("local");
    let original = Note::new("local", "finding", "Original source evidence")
        .with_name("Original finding")
        .with_properties(json!({"nested": [null, true, 7, "docs/guide.md"]}));
    let mut batch = CodeIngestBatch {
        entities: vec![],
        notes: vec![original.clone()],
        edges: vec![],
    };
    let mut candidates = preflight_secret_gate(&batch).unwrap();
    assert!(candidates.entities.is_empty());
    assert_eq!(candidates.notes.len(), 1);
    let prepared = candidates.notes.pop().unwrap();
    assert_eq!(prepared.note(), &original);
    batch.notes[0].content = "Changed after preflight".into();
    batch.notes[0].properties = Some(json!({"khive:secret_gate": "forged"}));
    let admission = persist_ingest_note(&fixture.runtime, &token, prepared)
        .await
        .unwrap();
    match admission {
        NoteCandidateAdmission::Legacy(note) => assert_eq!(note, original),
        other => panic!("empty production manifest must retain the legacy path: {other:?}"),
    }
    let persisted = fixture
        .runtime
        .notes(&token)
        .unwrap()
        .get_note(original.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(persisted, original);
    assert!(persisted.key.is_none());
}

#[tokio::test]
async fn note_candidate_namespace_refuses_before_write_and_matching_token_succeeds() {
    if crate::test_process::run_in_child() {
        return;
    }
    let fixture = Fixture::new();
    let local = fixture.token("local");
    let other = fixture.token("another");
    let note = Note::new("another", "finding", "Private fixture evidence");
    let prepared = prepare_ingest_note(&note, "note[0]").unwrap();
    let error = persist_ingest_note(&fixture.runtime, &local, prepared)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("namespace"), "{error}");
    assert!(fixture
        .runtime
        .notes(&other)
        .unwrap()
        .get_note(note.id)
        .await
        .unwrap()
        .is_none());
    let prepared = prepare_ingest_note(&note, "note[0]").unwrap();
    assert!(matches!(
        persist_ingest_note(&fixture.runtime, &other, prepared)
            .await
            .unwrap(),
        NoteCandidateAdmission::Legacy(_)
    ));
    assert_eq!(
        fixture
            .runtime
            .notes(&other)
            .unwrap()
            .get_note(note.id)
            .await
            .unwrap(),
        Some(note)
    );
}

#[tokio::test]
async fn clean_note_admission_preserves_absent_and_empty_properties() {
    if crate::test_process::run_in_child() {
        return;
    }
    let fixture = Fixture::new();
    let token = fixture.token("local");
    for properties in [None, Some(json!({}))] {
        let mut note = Note::new("local", "finding", "Ordinary evidence");
        note.properties = properties;
        let prepared = prepare_ingest_note(&note, "note[0]").unwrap();
        persist_ingest_note(&fixture.runtime, &token, prepared)
            .await
            .unwrap();
        assert_eq!(
            fixture
                .runtime
                .notes(&token)
                .unwrap()
                .get_note(note.id)
                .await
                .unwrap(),
            Some(note)
        );
    }
}
