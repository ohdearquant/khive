//! `ToolPack` self-registration factory and `PackRuntime` dispatch impl.

use async_trait::async_trait;
use serde_json::Value;

use khive_runtime::pack::PackRuntime;
use khive_runtime::{KhiveRuntime, NamespaceToken, RuntimeError, VerbRegistry};
use khive_types::{EntityTypeDef, HandlerDef, Pack, PackColumnAddition, PackSchemaPlan};

use crate::handlers;
use crate::vocab::{
    ENTITY_TYPES, PACK_NAME, TOOL_HANDLERS, TOOL_SCHEMA_COLUMN_ADDITIONS, TOOL_SCHEMA_PLAN_STMTS,
};

pub struct ToolPack {
    runtime: KhiveRuntime,
}

impl ToolPack {
    pub fn new(runtime: KhiveRuntime) -> Self {
        Self { runtime }
    }

    pub(crate) fn runtime(&self) -> &KhiveRuntime {
        &self.runtime
    }
}

impl Pack for ToolPack {
    const NAME: &'static str = PACK_NAME;
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &TOOL_HANDLERS;
    const REQUIRES: &'static [&'static str] = &["kg"];
    const ENTITY_TYPES: &'static [EntityTypeDef] = &ENTITY_TYPES;
    const SCHEMA_PLAN: Option<PackSchemaPlan> = Some(PackSchemaPlan {
        pack: PACK_NAME,
        statements: &TOOL_SCHEMA_PLAN_STMTS,
    });
    const SCHEMA_COLUMN_ADDITIONS: &'static [PackColumnAddition] = &TOOL_SCHEMA_COLUMN_ADDITIONS;
}

struct ToolPackFactory;

impl khive_runtime::PackFactory for ToolPackFactory {
    khive_runtime::pack_factory_metadata!(ToolPack);

    fn create(&self, runtime: KhiveRuntime) -> Box<dyn khive_runtime::PackRuntime> {
        Box::new(ToolPack::new(runtime))
    }
}

inventory::submit! { khive_runtime::PackRegistration(&ToolPackFactory) }

#[async_trait]
impl PackRuntime for ToolPack {
    khive_runtime::pack_runtime_metadata!();

    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let rt = self.runtime();
        match verb {
            "tool.register" => handlers::register(rt, token, params).await,
            "tool.unregister" => handlers::unregister(rt, token, params).await,
            "tool.correct_source" => handlers::correct_source(rt, token, params).await,
            "tool.ingest" => handlers::ingest(rt, registry, token, params).await,
            "tool.suggest" => handlers::suggest(rt, token, params).await,
            "tool.describe" => handlers::describe(rt, token, params).await,
            "tool.list" => handlers::list(rt, token, params).await,
            "tool.check" => handlers::check(rt, token, params).await,
            "tool.call" => handlers::call(rt, registry, token, params).await,
            "tool.request" => handlers::request(rt, registry, token, params).await,
            "tool.grant" => handlers::decide_request(rt, token, params, "granted").await,
            "tool.deny" => handlers::decide_request(rt, token, params, "denied").await,
            "tool.revoke" => handlers::decide_request(rt, token, params, "revoked").await,
            "tool.requests" => handlers::requests(rt, token, params).await,
            "tool.policy" => handlers::set_policy(rt, token, params).await,
            "tool.policy_delete" => handlers::delete_policy(rt, token, params).await,
            "tool.policies" => handlers::policies(rt, token, params).await,
            _ => Err(RuntimeError::InvalidInput(format!(
                "{PACK_NAME} pack does not handle verb {verb:?}"
            ))),
        }
    }
}
