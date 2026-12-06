use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use khive_runtime::{
    BackendId, KgNeighborRead, KhiveRuntime, Namespace, NamespaceToken, PackRegistry,
    RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::{
    Direction, Edge, GraphPath, NeighborHit, NeighborQuery, TraversalExecutionBudget,
    TraversalOptions, TraversalRequest,
};
use khive_storage::Entity;
use khive_types::EdgeRelation;
use uuid::Uuid;

const MICROS: i64 = 1_700_000_000_000_000;
const RESULT_LIMIT: usize = 1_000;

pub fn id(index: usize) -> Uuid {
    Uuid::from_u128((7305_u128 << 64) | (index as u128 + 1))
}

pub fn executor() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("hub benchmark executor")
}

pub struct Hub {
    pub runtime: KhiveRuntime,
    pub registry: VerbRegistry,
    pub token: NamespaceToken,
    pub degree: usize,
    pub backends: usize,
}

impl Hub {
    pub async fn new(degree: usize, backends: usize, hide_first: bool) -> Self {
        assert!([1, 3].contains(&backends));
        let runtimes: Vec<_> = (0..backends)
            .map(|index| {
                let runtime = KhiveRuntime::new(RuntimeConfig {
                    db_path: None,
                    backend_id: BackendId::parse(&format!("hub-{index}")).unwrap(),
                    packs: Vec::new(),
                    actor_id: Some("hub-benchmark".into()),
                    ..RuntimeConfig::no_embeddings()
                })
                .expect("isolated SQLite backend");
                let token = runtime.authorize(Namespace::local()).unwrap();
                // The screen queries both substrate tables, including an empty notes table.
                runtime.notes(&token).expect("initialize notes schema");
                runtime
                    .entities(&token)
                    .expect("initialize entities schema");
                runtime.graph(&token).expect("initialize graph schema");
                runtime
            })
            .collect();
        let runtime = runtimes[0].clone();
        let token = runtime.authorize(Namespace::local()).unwrap();
        let target_runtime = runtimes.last().unwrap();
        let root = Entity::minimal(id(0), "local", "concept", "hub", MICROS, MICROS);
        runtime
            .entities(&token)
            .unwrap()
            .upsert_entity(root)
            .await
            .unwrap();
        let targets = (1..=degree)
            .map(|index| {
                Entity::minimal(
                    id(index),
                    if hide_first && index == 1 {
                        "private"
                    } else {
                        "local"
                    },
                    "concept",
                    format!("target {index}"),
                    MICROS,
                    MICROS,
                )
            })
            .collect();
        let summary = target_runtime
            .entities(&token)
            .unwrap()
            .upsert_entities(targets)
            .await
            .unwrap();
        assert_eq!(summary.attempted, degree as u64);
        assert_eq!(summary.affected, degree as u64);
        assert_eq!(summary.failed, 0);
        let timestamp: DateTime<Utc> = DateTime::from_timestamp_micros(MICROS).unwrap();
        let edges = (1..=degree)
            .map(|index| Edge {
                id: id(degree + index).into(),
                namespace: "local".into(),
                source_id: id(0),
                target_id: id(index),
                relation: EdgeRelation::DependsOn,
                weight: 1.0,
                created_at: timestamp,
                updated_at: timestamp,
                deleted_at: None,
                metadata: None,
                target_backend: None,
            })
            .collect();
        let summary = runtime
            .graph(&token)
            .unwrap()
            .upsert_edges(edges)
            .await
            .unwrap();
        assert_eq!(summary.attempted, degree as u64);
        assert_eq!(summary.affected, degree as u64);
        assert_eq!(summary.failed, 0);
        let assigned = runtimes
            .iter()
            .enumerate()
            .skip(1)
            .map(|(index, runtime)| (format!("hub-owner-{index}"), runtime.clone()))
            .collect::<HashMap<_, _>>();
        let mut builder = VerbRegistryBuilder::new();
        // Use the production inventory constructor without loading dispatch packs or audit sinks.
        PackRegistry::register_packs_with_runtimes(&[], &assigned, &runtime, &mut builder).unwrap();
        let registry = builder.build().unwrap();
        assert!(
            registry
                .resolve_kg_read_by_id(&runtime, &token, id(degree), false)
                .await
                .unwrap()
                .is_some(),
            "the actual configured inventory must resolve the last target"
        );
        Self {
            runtime,
            registry,
            token,
            degree,
            backends,
        }
    }

    pub async fn neighbors(&self) -> Result<Vec<NeighborHit>, RuntimeError> {
        self.registry
            .neighbors_for_kg_read(
                &self.runtime,
                &self.token,
                id(0),
                KgNeighborRead {
                    query: NeighborQuery {
                        direction: Direction::Out,
                        relations: None,
                        limit: Some(self.degree as u32),
                        min_weight: None,
                    },
                    after: None,
                    neighbor_kinds: None,
                    enrich: false,
                    namespace: None,
                },
            )
            .await
    }

    pub async fn traverse(&self) -> Result<Vec<GraphPath>, RuntimeError> {
        let paths = self
            .runtime
            .traverse(
                &self.token,
                TraversalRequest {
                    roots: vec![id(0)],
                    options: TraversalOptions {
                        limit: Some(RESULT_LIMIT as u32),
                        ..TraversalOptions::new(1)
                    },
                    include_roots: true,
                    include_properties: false,
                    // A fresh work/time budget belongs to every measured call.
                    execution_budget: TraversalExecutionBudget::default(),
                },
            )
            .await?;
        super::screen::finish_traverse(self, paths).await
    }

    pub async fn verify(&self) {
        let expected: BTreeSet<_> = (1..=self.degree).map(id).collect();
        let hits = self.neighbors().await.expect("complete warm neighbors");
        assert_eq!(hits.len(), self.degree);
        assert_eq!(
            hits.iter().map(|hit| hit.node_id).collect::<BTreeSet<_>>(),
            expected
        );
        let paths = self.traverse().await.expect("complete warm traversal");
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].root_id, id(0));
        assert_eq!(paths[0].nodes.len(), self.degree.min(RESULT_LIMIT) + 1);
        let ids: BTreeSet<_> = paths[0].nodes.iter().map(|node| node.node_id).collect();
        assert_eq!(ids.len(), paths[0].nodes.len());
        assert!(ids.contains(&id(0)));
        assert!(ids
            .iter()
            .all(|value| *value == id(0) || expected.contains(value)));
    }
}

pub async fn controls() {
    for backends in [1, 3] {
        let hub = Hub::new(2, backends, true).await;
        let expected: BTreeSet<_> = if super::screen::ENABLED {
            [id(2)].into_iter().collect()
        } else {
            [id(1), id(2)].into_iter().collect()
        };
        let hits = hub.neighbors().await.unwrap();
        assert_eq!(
            hits.iter().map(|hit| hit.node_id).collect::<BTreeSet<_>>(),
            expected
        );
        let paths = hub.traverse().await.unwrap();
        let actual: BTreeSet<_> = paths
            .iter()
            .flat_map(|path| path.nodes.iter())
            .map(|node| node.node_id)
            .filter(|value| *value != id(0))
            .collect();
        assert_eq!(
            actual, expected,
            "the hidden-target control must distinguish the revisions"
        );
        for failed in [
            khive_storage::scope_request_read_deadline(std::time::Duration::ZERO, hub.neighbors())
                .await
                .map(|_| ()),
            khive_storage::scope_request_read_deadline(std::time::Duration::ZERO, hub.traverse())
                .await
                .map(|_| ()),
        ] {
            assert!(
                matches!(failed, Err(RuntimeError::Storage(_))),
                "a failed read is not an empty fast result: {failed:?}"
            );
        }
        super::screen::verify_remote_failure(&hub).await;
    }
    eprintln!(
        "hub-scope controls passed: revision_screened={}",
        super::screen::ENABLED
    );
}
