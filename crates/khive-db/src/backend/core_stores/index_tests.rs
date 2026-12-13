use crate::backend::store_accessor_index_tests::{self as cases, Route};

#[tokio::test]
async fn lazy_core_annotation_reads_repair_graph_and_notes_owned_indexes_without_reopen() {
    cases::annotation_index_repair(Route::LazyCore).await;
}

#[tokio::test]
async fn lazy_core_message_reads_repair_each_owned_forced_index_on_every_pinned_read_route() {
    cases::message_index_repair(Route::LazyCore).await;
}

#[tokio::test]
async fn lazy_core_traversal_repairs_forced_indexes_before_walk_without_spending_work_budget() {
    cases::traversal_index_repair(Route::LazyCore).await;
}

#[tokio::test]
async fn lazy_core_readonly_forced_index_failures_do_not_repair_or_acquire_writer() {
    cases::readonly_index_failure(Route::LazyCore).await;
}

#[tokio::test]
async fn lazy_core_other_sqlite_failures_keep_their_original_read_label_and_do_not_repair() {
    cases::unrelated_sqlite_failure(Route::LazyCore).await;
}

#[tokio::test]
async fn in_memory_missing_index_repair_releases_the_shared_writer_reader_lease() {
    cases::writer_lease_release(Route::LazyCore).await;
}
