use super::*;
use khive_storage::transfer::IMPORT_NDJSON_OP;

#[test]
fn negative_attachment_counts_name_the_column_and_refuse_import() {
    for (index, column) in ["total", "entity", "note"].into_iter().enumerate() {
        let mut row = [0; 3];
        row[index] = -1;
        let StorageError::Driver {
            capability: StorageCapability::Sql,
            operation,
            source,
        } = checked_counts(IMPORT_NDJSON_OP, row).unwrap_err()
        else {
            panic!("expected a SQL driver error for {column}");
        };
        assert_eq!(operation, IMPORT_NDJSON_OP);
        assert_eq!(
            source.to_string(),
            format!("negative attachment count in {column}: -1")
        );
    }
    let counts = |row| checked_counts(IMPORT_NDJSON_OP, row).unwrap();
    assert_eq!(counts([0; 3]), AttachmentCounts::default());
    assert_eq!(
        counts([7, 2, 5]),
        AttachmentCounts {
            total: 7,
            entity: 2,
            note: 5,
        }
    );
    assert_eq!(counts([i64::MAX, 0, i64::MAX]).total, i64::MAX as u64);
}
