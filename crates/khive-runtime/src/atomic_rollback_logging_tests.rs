use std::io::Write;
use std::sync::{Arc, Mutex};

use khive_storage::SqlStatement;

use crate::{
    runtime_error_value, DomainDisposition, KhiveRuntime, Namespace, NotePatch, RuntimeConfig,
};

#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_rolled_back_note_update_logs_its_cause_once_and_keeps_the_reply_redacted() {
    const CAUSE: &str = "atomic rollback private storage cause";
    let directory = tempfile::tempdir().unwrap();
    let runtime = KhiveRuntime::new_for_test(RuntimeConfig {
        db_path: Some(directory.path().join("rollback-logging.db")),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let note = runtime
        .create_note(&token, "observation", None, "original", None, None, vec![])
        .await
        .unwrap();
    {
        let access = runtime.sql();
        let mut writer = access.writer().await.unwrap();
        writer
            .execute(SqlStatement::new(
                "CREATE TRIGGER refuse_logged_note_update BEFORE UPDATE ON notes \
                 BEGIN SELECT RAISE(ABORT, 'atomic rollback private storage cause'); END",
                vec![],
            ))
            .await
            .unwrap();
    }

    let logs = CapturedLogs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || writer.clone())
        .finish();
    // Keep a second dispatcher alive so concurrent tests cannot cache the
    // rollback callsite as disabled before the capture is registered.
    let _second_dispatcher = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let error = runtime
        .update_note_with_embedding_report(
            &token,
            note.id,
            NotePatch {
                content: Some("changed".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    let reply = runtime_error_value(error, DomainDisposition::NotCommitted).to_string();
    assert!(reply.contains("note update rolled back"), "{reply}");
    assert!(reply.contains("failed in storage"), "{reply}");
    assert!(!reply.contains(CAUSE), "{reply}");
    assert!(!reply.contains("SqlError"), "{reply}");

    let captured = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let rollbacks: Vec<_> = captured
        .lines()
        .filter(|line| line.contains("atomic unit rolled back"))
        .collect();
    assert_eq!(rollbacks.len(), 1, "{captured}");
    let warning = rollbacks[0];
    assert!(warning.contains("WARN"), "{warning}");
    assert!(warning.contains("failed_op_index=0"), "{warning}");
    assert!(warning.contains("failure=SqlError"), "{warning}");
    assert!(warning.contains(CAUSE), "{warning}");
    assert_eq!(
        runtime
            .notes(&token)
            .unwrap()
            .get_note(note.id)
            .await
            .unwrap()
            .unwrap(),
        note,
        "the failed update must leave the note unchanged"
    );
}
