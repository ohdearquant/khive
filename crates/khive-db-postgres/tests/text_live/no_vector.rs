//! A database without the pgvector extension, opened by a role that cannot create it.

use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores};
use khive_storage::{
    Entity, EntityStore, SubstrateKind, TextQueryMode, TextSearch, TextSearchRequest,
    VectorSearchRequest, VectorStoreFactory,
};
use uuid::Uuid;

use super::{drop_schema, fresh_schema, make_doc, ns_filter};

fn vector_query() -> VectorSearchRequest {
    VectorSearchRequest {
        query_vectors: vec![vec![1.0, 0.0, 0.0]],
        top_k: 5,
        namespace: None,
        kind: None,
        embedding_model: None,
        filter: None,
        backend_hints: None,
    }
}

fn with_causes(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

#[tokio::test]
async fn a_store_without_pgvector_serves_graph_and_text_and_refuses_vector_writes_by_name() {
    let Some(url) = crate::common::live_url_without_vector() else {
        return;
    };
    let schema = fresh_schema("no_vector");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("a store opens and migrates without pgvector");
    let stores = PostgresStores::new(writer);
    crate::common::take_test_claim(&stores, "no-vector", "holder").await;

    let entity_id = Uuid::new_v4();
    stores
        .upsert_entity(Entity::minimal(
            entity_id, "ns", "concept", "Alpha", 100, 200,
        ))
        .await
        .expect("graph write without pgvector");
    assert!(stores
        .get_entity(entity_id)
        .await
        .expect("graph read without pgvector")
        .is_some());

    let doc_id = Uuid::new_v4();
    stores
        .upsert_document(make_doc(doc_id, "ns", Some("Quartz"), "quartz search body"))
        .await
        .expect("text write without pgvector");
    let hits = stores
        .search(TextSearchRequest {
            query: "quartz".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 5,
            snippet_chars: 0,
        })
        .await
        .expect("text search without pgvector");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].subject_id, doc_id);

    let vectors = VectorStoreFactory::open(&stores, "demo_3d", "model-a", 3, "ns")
        .expect("open vector store");
    let before = vectors
        .search(vector_query())
        .await
        .expect("vector search with no vector table");
    assert!(before.is_empty(), "{before:?}");

    let error = vectors
        .insert(
            Uuid::new_v4(),
            SubstrateKind::Note,
            "ns",
            "note.content",
            vec![vec![1.0, 0.0, 0.0]],
        )
        .await
        .expect_err("a vector write without pgvector is refused");
    let message = with_causes(&error);
    assert!(
        message.contains("pgvector extension (\"vector\")"),
        "{message}"
    );

    let after = vectors
        .search(vector_query())
        .await
        .expect("vector search after the refused write");
    assert!(after.is_empty(), "{after:?}");

    // A read-only open of the same schema serves vector reads without touching the extension.
    let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("read-only open without pgvector");
    let ro_stores = PostgresStores::new(reader);
    let ro_vectors = VectorStoreFactory::open(&ro_stores, "demo_3d", "model-a", 3, "ns")
        .expect("open read-only vector store");
    let ro_hits = ro_vectors
        .search(vector_query())
        .await
        .expect("read-only vector search without pgvector");
    assert!(ro_hits.is_empty(), "{ro_hits:?}");

    let mut probe = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("reopen");
    let installed = crate::common::count(
        &mut probe,
        "SELECT count(*) FROM pg_catalog.pg_extension WHERE extname = 'vector'",
    )
    .await;
    assert_eq!(installed, 0, "no path may have created the extension");

    drop(ro_vectors);
    drop(ro_stores);
    drop(vectors);
    drop(stores);
    drop_schema(&mut probe).await;
}
