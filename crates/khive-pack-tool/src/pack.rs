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
        postgres: &[],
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

/// Remove a `help` argument that asks for the verb to run. Every verb accepts
/// `help` without declaring it (the universal parameters of
/// `khive_runtime::input_schema`): `help=true` is answered by the registry with
/// the verb's description and does not reach this pack, so the values that
/// arrive here are `false` and `null`, which run the verb. Any other value is
/// refused rather than ignored, so a malformed request for the description
/// does not run a verb that writes.
fn take_help_argument(verb: &str, mut params: Value) -> Result<Value, RuntimeError> {
    if let Some(object) = params.as_object_mut() {
        match object.get("help") {
            None => {}
            Some(Value::Bool(false) | Value::Null) => {
                object.remove("help");
            }
            Some(_) => {
                return Err(RuntimeError::InvalidInput(format!(
                    "{verb}: help must be false or omitted to run the verb; \
                     help=true returns its description"
                )));
            }
        }
    }
    Ok(params)
}

/// Refuse a top-level argument the verb does not declare, naming it and the
/// arguments the verb accepts, so a misspelled or invented argument (for
/// example `trust_origin` for `trust`) is never silently ignored. The accepted
/// list is read from the same declarations `help=true` renders. A refused name
/// is masked as a gate probe before it is shown. `tool.unregister`,
/// `tool.correct_source` and `tool.restore` keep their own refusals.
fn refuse_undeclared_arguments(verb: &str, params: &Value) -> Result<(), RuntimeError> {
    use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};

    if matches!(
        verb,
        "tool.unregister" | "tool.correct_source" | "tool.restore"
    ) {
        return Ok(());
    }
    let (Some(handler), Some(object)) = (
        TOOL_HANDLERS.iter().find(|handler| handler.name == verb),
        params.as_object(),
    ) else {
        return Ok(());
    };
    let Some(name) = object.keys().find(|name| {
        !handler
            .params
            .iter()
            .any(|param| param.name == name.as_str())
    }) else {
        return Ok(());
    };
    let shown = mask_for_redaction_surface(RedactionSurface::GateProbe, name);
    let accepted: Vec<&str> = handler.params.iter().map(|param| param.name).collect();
    Err(RuntimeError::InvalidInput(format!(
        "{verb}: unknown parameter {shown:?}; accepted: {}",
        accepted.join(", ")
    )))
}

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
        let params = take_help_argument(verb, params)?;
        refuse_undeclared_arguments(verb, &params)?;
        let rt = self.runtime();
        match verb {
            "tool.register" => handlers::register(rt, token, params).await,
            "tool.unregister" => handlers::unregister(rt, token, params).await,
            "tool.correct_source" => handlers::correct_source(rt, token, params).await,
            "tool.restore" => handlers::restore(rt, token, params).await,
            "tool.ingest" => handlers::ingest(rt, registry, token, params).await,
            "tool.suggest" => handlers::suggest(rt, token, params).await,
            "tool.describe" => handlers::describe(rt, token, params).await,
            "tool.read" => handlers::read(rt, token, params).await,
            "tool.list" => handlers::list(rt, token, params).await,
            "tool.check" => handlers::check(rt, token, params).await,
            "tool.call" => handlers::call(rt, registry, token, params).await,
            "tool.request" => handlers::request(rt, registry, token, params).await,
            "tool.grant" => handlers::grant(rt, token, params).await,
            "tool.deny" => handlers::deny(rt, token, params).await,
            "tool.revoke" => handlers::revoke(rt, token, params).await,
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

#[cfg(test)]
#[path = "pack_tests.rs"]
mod tests;
