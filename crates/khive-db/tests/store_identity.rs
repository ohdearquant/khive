use std::sync::Arc;

use khive_db::StorageBackend;
use khive_storage::{same_store, SqlAccess};

#[test]
fn two_in_memory_backends_are_two_stores_and_one_backend_is_one() {
    let first = StorageBackend::memory().expect("in-memory backend");
    let second = StorageBackend::memory().expect("in-memory backend");
    let first_sql: Arc<dyn SqlAccess> = first.sql();
    let first_sql_again = first.sql();
    let second_sql = second.sql();

    assert!(
        same_store(first_sql.as_ref(), first_sql_again.as_ref()),
        "two bridges over one pool"
    );
    assert!(
        same_store(&first, first_sql.as_ref()),
        "a backend and its bridge"
    );
    assert!(
        !same_store(first_sql.as_ref(), second_sql.as_ref()),
        "two in-memory pools"
    );
    let identity = first_sql.store_identity().expect("named");
    assert!(identity.starts_with("sqlite:memory:"), "{identity}");
}

#[cfg(any(unix, windows))]
#[test]
fn a_database_file_is_one_store_across_reopen_and_alias_and_two_files_are_two() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("main.db");
    let first = StorageBackend::sqlite_for_test(&path).unwrap();
    let identity = first
        .store_identity()
        .expect("a file-backed store names its identity");
    assert!(identity.starts_with("sqlite:file:"), "{identity}");

    let other = StorageBackend::sqlite_for_test(dir.path().join("other.db")).unwrap();
    assert!(!same_store(&first, &other), "two files");
    let memory = StorageBackend::memory().unwrap();
    assert!(!same_store(&first, &memory), "a file and a memory pool");
    drop(first);

    // Reopened through another spelling of the same path, the store names the same identity.
    let alias = dir.path().join(".").join("main.db");
    let reopened = StorageBackend::sqlite_for_test(&alias).unwrap();
    assert_eq!(
        reopened.store_identity().as_deref(),
        Some(identity.as_str())
    );
}
