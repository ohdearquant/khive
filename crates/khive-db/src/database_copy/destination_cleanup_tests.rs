use super::*;

fn paths() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.db");
    std::fs::write(&source, b"unrelated source data").unwrap();
    let source = source.canonicalize().unwrap();
    let output = source.parent().unwrap().join("copy.db");
    (directory, source, output)
}

fn refusal(result: StorageResult<Destination>) -> String {
    match result {
        Ok(_) => panic!("identity failure must not admit a copy"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn pre_statement_cleanup_preserves_new_sidecar_and_replacement_data() {
    for replace in [false, true] {
        let (_directory, source, output) = paths();
        let mut destination = Destination::create(&output, &source).unwrap();
        let journal = sidecar(&output, "-journal");
        std::fs::write(&journal, b"unrelated sidecar introduced after preflight").unwrap();
        let saved = output.with_extension("held");
        if replace {
            std::fs::rename(&output, &saved).unwrap();
            std::fs::write(&output, b"replacement data").unwrap();
        }
        destination.cleanup().unwrap();
        assert_eq!(
            std::fs::read(&journal).unwrap(),
            b"unrelated sidecar introduced after preflight"
        );
        assert_eq!(std::fs::read(&source).unwrap(), b"unrelated source data");
        if replace {
            assert_eq!(std::fs::read(&output).unwrap(), b"replacement data");
            assert!(saved.exists());
        } else {
            assert!(!output.exists(), "the identified placeholder is ours");
        }
    }
}

#[test]
fn attempted_statement_keeps_the_accepted_journal_cleanup() {
    let (_directory, source, output) = paths();
    let mut destination = Destination::create(&output, &source).unwrap();
    destination.begin_statement();
    let journal = sidecar(&output, "-journal");
    std::fs::write(&journal, b"partial output journal").unwrap();
    destination.cleanup().unwrap();
    assert!(!output.exists());
    assert!(!journal.exists());
    assert_eq!(std::fs::read(&source).unwrap(), b"unrelated source data");
}

#[test]
fn first_identity_failure_retries_only_to_clean_the_identified_placeholder() {
    let (_directory, source, output) = paths();
    let journal = sidecar(&output, "-journal");
    let mut attempts = 0;
    let error = refusal(Destination::create_identified(&output, &source, |file| {
        attempts += 1;
        if attempts == 1 {
            std::fs::write(&journal, b"unrelated pre-statement sidecar").unwrap();
            Err(std::io::Error::other("injected first identity failure"))
        } else {
            database_file_identity_from_file(file)
        }
    }));
    assert_eq!(attempts, 2);
    assert!(error.contains("injected first identity failure"), "{error}");
    assert!(error.contains(&output.display().to_string()), "{error}");
    assert!(!output.exists());
    assert_eq!(
        std::fs::read(&journal).unwrap(),
        b"unrelated pre-statement sidecar"
    );
    assert_eq!(std::fs::read(&source).unwrap(), b"unrelated source data");
}

#[test]
fn persistent_identity_failure_reports_the_retained_destination() {
    let (_directory, source, output) = paths();
    let mut attempts = 0;
    let error = refusal(Destination::create_identified(&output, &source, |_| {
        attempts += 1;
        Err(std::io::Error::other(
            "injected persistent identity failure",
        ))
    }));
    assert_eq!(attempts, 2);
    assert!(error.contains("destination retained at"), "{error}");
    assert!(error.contains(&output.display().to_string()), "{error}");
    assert!(
        error.contains("could not establish its identity"),
        "{error}"
    );
    assert!(output.exists());
    assert_eq!(std::fs::metadata(&output).unwrap().len(), 0);
    assert_eq!(std::fs::read(&source).unwrap(), b"unrelated source data");
}
