//! Run the query strings in the runtime API documentation against a real graph.

use std::collections::BTreeSet;

use khive_runtime::{KhiveRuntime, Namespace, RuntimeConfig};
use khive_storage::EdgeRelation;

#[tokio::test]
async fn every_documented_edge_query_example_returns_the_named_records() {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    // The query's substrate-neutral source also reads notes, even in this
    // entity-only fixture. Initialize their real schema through the store API.
    runtime.notes(&token).unwrap();
    let mut concepts = Vec::new();
    for name in ["Base", "Extension"] {
        let (entity, _) = runtime
            .create_entity_with_embedding_report(&token, "concept", None, name, None, None, vec![])
            .await
            .unwrap();
        concepts.push(entity.id);
    }
    runtime
        .link(
            &token,
            concepts[1],
            concepts[0],
            EdgeRelation::Extends,
            1.0,
            None,
        )
        .await
        .unwrap();
    runtime
        .create_entity_with_embedding_report(
            &token,
            "artifact",
            None,
            "Unrelated artifact",
            None,
            None,
            vec![],
        )
        .await
        .unwrap();

    // Read the documentation itself: a changed example cannot leave a copied
    // test query green. Every advertised syntax line must contain one query.
    let source = include_str!("../src/operations/edge_query.rs");
    let mut languages = BTreeSet::new();
    for line in source.lines() {
        let Some(doc) = line.trim().strip_prefix("/// ") else {
            continue;
        };
        let Some((language, example)) = doc.split_once(" syntax: ") else {
            continue;
        };
        let query = example
            .strip_prefix('`')
            .and_then(|example| example.strip_suffix('`'))
            .expect("a syntax example is one complete inline query");
        assert!(languages.insert(language), "duplicate {language} example");
        let rows = runtime
            .query(&token, query)
            .await
            .unwrap_or_else(|error| panic!("documented {language} query {query:?}: {error}"));
        match language {
            "GQL" => {
                assert_eq!(rows.len(), 1, "{query}");
                assert_eq!(rows[0].text("a_id").unwrap(), concepts[1].to_string());
                assert_eq!(rows[0].text("b_id").unwrap(), concepts[0].to_string());
            }
            "SPARQL" => {
                assert_eq!(rows.len(), 1, "{query}");
                assert_eq!(rows[0].text("a_id").unwrap(), concepts[1].to_string());
            }
            other => panic!("add an explicit result oracle for {other}"),
        }
    }
    assert_eq!(languages, BTreeSet::from(["GQL", "SPARQL"]));
}
