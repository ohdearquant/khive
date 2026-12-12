//! `CodePack` struct, `Pack` impl, self-registration factory, and `PackRuntime` impl.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use khive_runtime::pack::PackRuntime;
use khive_runtime::{
    KhiveRuntime, KindHook, NamespaceToken, NoteKindSpec, RuntimeError, VerbRegistry,
};
use khive_types::{EdgeEndpointRule, HandlerDef, Pack};

use crate::hook::FindingHook;
use crate::vocab::{CODE_EDGE_RULES, CODE_HANDLERS, CODE_NOTE_KIND_SPECS};

/// Code ontology pack — additive edge rules over four concept subtypes, the
/// `finding` audit-observation note kind, and source ingest plus registered-map read verbs (ADR-085, ADR-139).
///
/// See `crates/khive-pack-code/docs/code-ontology.md`.
pub struct CodePack {
    pub(crate) runtime: KhiveRuntime,
}

impl Pack for CodePack {
    const NAME: &'static str = "code";
    const NOTE_KINDS: &'static [&'static str] = &["finding"];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &CODE_HANDLERS;
    const EDGE_RULES: &'static [EdgeEndpointRule] = &CODE_EDGE_RULES;
    const REQUIRES: &'static [&'static str] = &["kg"];
    const NOTE_KIND_SPECS: &'static [NoteKindSpec] = &CODE_NOTE_KIND_SPECS;
    const SCHEMA_PLAN: Option<khive_runtime::PackSchemaPlan> =
        Some(khive_runtime::PackSchemaPlan {
            pack: "code",
            statements: &[],
            postgres: &[],
        });
}

impl CodePack {
    /// Bind the code vocabulary and source-map verbs to `runtime`.
    pub fn new(runtime: KhiveRuntime) -> Self {
        Self { runtime }
    }
}

struct CodePackFactory;

impl khive_runtime::PackFactory for CodePackFactory {
    khive_runtime::pack_factory_metadata!(CodePack);

    fn create(&self, runtime: KhiveRuntime) -> Box<dyn khive_runtime::PackRuntime> {
        Box::new(CodePack::new(runtime))
    }
}

inventory::submit! { khive_runtime::PackRegistration(&CodePackFactory) }

#[async_trait]
impl PackRuntime for CodePack {
    khive_runtime::pack_runtime_metadata!();

    fn kind_hook(&self, kind: &str) -> Option<Arc<dyn KindHook>> {
        match kind {
            "finding" => Some(Arc::new(FindingHook)),
            _ => None,
        }
    }

    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        _registry: &VerbRegistry,
        _token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        match verb {
            "code.ingest" => self.handle_ingest(params).await,
            "code.list" => self.handle_list(params).await,
            "code.search" => self.handle_search(params).await,
            "code.deps" => self.handle_deps(params).await,
            "code.coupling" | "code.health" | "code.cycles" => {
                self.handle_analysis(verb, params).await
            }
            _ => Err(RuntimeError::InvalidInput(format!(
                "code pack does not handle verb {verb:?}"
            ))),
        }
    }
}

#[cfg(test)]
#[path = "pack_tests.rs"]
mod tests;
