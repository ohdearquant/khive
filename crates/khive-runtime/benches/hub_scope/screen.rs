use khive_runtime::{KhiveRuntime, RuntimeError};
use khive_storage::types::GraphPath;

use super::fixture::{id, Hub};

pub const ENABLED: bool = true;

// The Runtime calls made by the KG traverse handler after runtime.traverse.
// No pack dispatch, argument parsing, JSON conversion or audit is timed.
pub async fn finish_traverse(
    hub: &Hub,
    mut paths: Vec<GraphPath>,
) -> Result<Vec<GraphPath>, RuntimeError> {
    let outside = hub
        .registry
        .kg_ids_outside_read_scope_elsewhere(
            &hub.runtime,
            &hub.token,
            paths
                .iter()
                .flat_map(|path| path.nodes.iter().map(|node| node.node_id))
                .filter(|node| *node != id(0))
                .collect(),
        )
        .await?;
    KhiveRuntime::drop_path_nodes(&mut paths, &outside);
    Ok(paths)
}

pub async fn verify_remote_failure(hub: &Hub) {
    if hub.backends == 3 {
        let result = khive_storage::scope_request_read_deadline(
            std::time::Duration::ZERO,
            hub.registry
                .kg_ids_outside_read_scope_elsewhere(&hub.runtime, &hub.token, vec![id(1)]),
        )
        .await;
        assert!(
            matches!(result, Err(RuntimeError::Storage(_))),
            "remote screen must propagate an actual storage refusal: {result:?}"
        );
    }
}
