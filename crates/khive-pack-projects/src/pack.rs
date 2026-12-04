//! Handler table, inventory registration and dispatch for the projects pack.

use async_trait::async_trait;
use serde_json::Value;

use khive_runtime::pack::PackRuntime;
use khive_runtime::{KhiveRuntime, NamespaceToken, RuntimeError, VerbRegistry};
use khive_types::{HandlerDef, IdResolutionMode, ParamDef, VerbCategory, Visibility};

use crate::{handlers, ProjectsPack, PACK_NAME};

pub(crate) static PROJECTS_HANDLERS: [HandlerDef; 2] = [
    HandlerDef {
        name: "projects.list",
        description: "List the registered projects the caller maintains: name, repository, \
                      visibility, and for each served store its schema version, or for a \
                      project that is not served the install stage that failed.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "projects.describe",
        description: "Describe one registered project the caller maintains: entity and note \
                      counts per layer (curated, machine, inbox, and records with no layer), \
                      open proposals, open inbox notes per kind, and the age of the oldest \
                      open inbox note. Counts cover the caller's visible namespaces.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[ParamDef {
            name: "project",
            param_type: "string",
            required: true,
            description: "The registered project name.",
            resolution_mode: IdResolutionMode::NotApplicable,
        }],
    },
];

struct ProjectsPackFactory;

impl khive_runtime::PackFactory for ProjectsPackFactory {
    khive_runtime::pack_factory_metadata!(ProjectsPack);
    fn create(&self, runtime: KhiveRuntime) -> Box<dyn khive_runtime::PackRuntime> {
        Box::new(ProjectsPack::new(runtime))
    }
}

inventory::submit! { khive_runtime::PackRegistration(&ProjectsPackFactory) }

#[async_trait]
impl PackRuntime for ProjectsPack {
    khive_runtime::pack_runtime_metadata!();

    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        _registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        match verb {
            "projects.list" => handlers::list(self.runtime(), token),
            "projects.describe" => handlers::describe(self.runtime(), token, &params).await,
            _ => Err(RuntimeError::InvalidInput(format!(
                "{PACK_NAME} pack does not handle verb {verb:?}"
            ))),
        }
    }
}
