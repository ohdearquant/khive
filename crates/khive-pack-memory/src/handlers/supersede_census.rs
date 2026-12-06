use khive_runtime::{
    CensusNamespace, MemoryCensusError, MemoryCensusFinding, MemoryCensusScope, NamespaceToken,
    RuntimeError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::common::decode_params;
use crate::MemoryPack;

const NOTICE: &str = "Targets in declared owned namespaces are listed too and may reflect intentional writes. Only the selected local store is checked, and remote targets are reported without lookup.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CensusParams {
    cursor: Option<String>,
}

fn namespace(value: CensusNamespace) -> String {
    match value {
        CensusNamespace::Readable(name) => name,
        CensusNamespace::Unreadable => "unreadable".into(),
    }
}

fn finding(value: MemoryCensusFinding) -> Value {
    match value {
        MemoryCensusFinding::Property {
            carrier_id,
            carrier_namespace,
            stored_value,
            target_namespace,
        } => json!({
            "kind": "property", "carrier_id": carrier_id,
            "carrier_namespace": carrier_namespace, "stored_value": stored_value,
            "target_namespace": namespace(target_namespace),
        }),
        MemoryCensusFinding::Edge {
            edge_id,
            edge_namespace,
            source_namespace,
            target_namespace,
        } => json!({
            "kind": "edge", "edge_id": edge_id, "edge_namespace": edge_namespace,
            "source_namespace": namespace(source_namespace),
            "target_namespace": namespace(target_namespace),
        }),
        MemoryCensusFinding::RemoteTarget {
            edge_id,
            edge_namespace,
        } => json!({
            "kind": "remote_target", "edge_id": edge_id, "edge_namespace": edge_namespace,
        }),
        MemoryCensusFinding::LocalDangling {
            edge_id,
            edge_namespace,
        } => json!({
            "kind": "local_dangling", "edge_id": edge_id, "edge_namespace": edge_namespace,
        }),
    }
}

fn refusal(error: MemoryCensusError) -> RuntimeError {
    match error {
        MemoryCensusError::Read(error) => error,
        MemoryCensusError::MalformedRow => RuntimeError::Internal(
            "memory.supersede_census: memory census encountered an invalid stored row".into(),
        ),
        error @ (MemoryCensusError::CursorUnavailable
        | MemoryCensusError::CarrierChanged
        | MemoryCensusError::EdgeChanged) => {
            RuntimeError::InvalidInput(format!("memory.supersede_census: {error}"))
        }
    }
}

impl MemoryPack {
    pub(crate) async fn handle_supersede_census(
        &self,
        token: &NamespaceToken,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let params: CensusParams = decode_params(params).map_err(|error| {
            RuntimeError::InvalidInput(format!("memory.supersede_census: invalid params: {error}"))
        })?;
        let page = MemoryCensusScope::new(&self.runtime, token)
            .page(params.cursor.as_deref())
            .await
            .map_err(refusal)?;
        Ok(json!({
            "findings": page.findings.into_iter().map(finding).collect::<Vec<_>>(),
            "examined": page.examined,
            "next_cursor": page.next,
            "notice": NOTICE,
        }))
    }
}
