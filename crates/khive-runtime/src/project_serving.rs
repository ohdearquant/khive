//! The projects a server serves (ADR-226 Decision 3), as it built them at
//! boot: one install per registered project, or the install stage that
//! failed. The server records them once on the main runtime; the `project`
//! selector and the projects pack both read that one record.

use std::collections::BTreeMap;
use std::sync::Arc;

use khive_db::ConnectionPool;

use crate::{KhiveRuntime, RegisteredProject, RuntimeError, VerbRegistry};

/// One registered project as the server serves it: the validated entry, the
/// runtime over its store file, and a registry holding the kg pack over that
/// runtime alone.
pub struct ProjectInstall {
    project: RegisteredProject,
    runtime: Arc<KhiveRuntime>,
    registry: VerbRegistry,
}

impl ProjectInstall {
    /// Pair an entry with the runtime and registry built over its store.
    pub fn new(
        project: RegisteredProject,
        runtime: Arc<KhiveRuntime>,
        registry: VerbRegistry,
    ) -> Self {
        Self {
            project,
            runtime,
            registry,
        }
    }

    /// The validated registry entry.
    pub fn project(&self) -> &RegisteredProject {
        &self.project
    }

    /// The runtime over the project's store file.
    pub fn runtime(&self) -> &Arc<KhiveRuntime> {
        &self.runtime
    }

    /// The registry that answers requests naming this project.
    pub fn registry(&self) -> &VerbRegistry {
        &self.registry
    }
}

/// Every project a server serves, by name, and every registered project
/// whose install failed, with the stage that failed.
#[derive(Default)]
pub struct ProjectServing {
    installs: BTreeMap<String, ProjectInstall>,
    unserved: BTreeMap<String, (RegisteredProject, &'static str)>,
}

impl ProjectServing {
    /// Index installs by project name. Names are unique because the registry
    /// rejects duplicates at load.
    pub fn new(installs: impl IntoIterator<Item = ProjectInstall>) -> Self {
        Self {
            installs: installs
                .into_iter()
                .map(|install| (install.project.name().to_string(), install))
                .collect(),
            unserved: BTreeMap::new(),
        }
    }

    /// Record registered projects that are not served, each with the install
    /// stage that failed, so a request naming one is answered as such.
    pub fn with_unserved(
        mut self,
        unserved: impl IntoIterator<Item = (RegisteredProject, &'static str)>,
    ) -> Self {
        self.unserved.extend(
            unserved
                .into_iter()
                .map(|(project, stage)| (project.name().to_string(), (project, stage))),
        );
        self
    }

    /// Resolve one named project for the maintainer channel (ADR-226 D3/D4).
    /// Only a maintainer of this entry may learn its installation status.
    pub fn admit_maintainer<'a>(
        serving: Option<&'a Self>,
        name: &str,
        actor: &str,
        verb: &str,
    ) -> Result<&'a ProjectInstall, RuntimeError> {
        let denied =
            || RuntimeError::permission_denied(verb, "caller does not hold the maintainer role");
        let serving = serving.ok_or_else(denied)?;
        if let Some(install) = serving.get(name) {
            return install
                .project()
                .is_maintainer(actor)
                .then_some(install)
                .ok_or_else(denied);
        }
        let (_, stage) = serving
            .unserved
            .get(name)
            .filter(|(project, _)| project.is_maintainer(actor))
            .ok_or_else(denied)?;
        Err(RuntimeError::InvalidInput(format!(
            "project {name:?} is registered, not served: its install failed at {stage}; the \
             server log carries the error"
        )))
    }

    /// The install stage that failed for a registered project that is not
    /// served.
    pub fn unserved_stage(&self, name: &str) -> Option<&'static str> {
        self.unserved.get(name).map(|(_, stage)| *stage)
    }

    /// Every registered project that is not served, in name order, with the
    /// install stage that failed.
    pub fn unserved(&self) -> impl Iterator<Item = (&RegisteredProject, &'static str)> {
        self.unserved
            .values()
            .map(|(project, stage)| (project, *stage))
    }

    /// The install serving `name`, if one is registered.
    pub fn get(&self, name: &str) -> Option<&ProjectInstall> {
        self.installs.get(name)
    }

    /// Every install, in name order.
    pub fn installs(&self) -> impl Iterator<Item = &ProjectInstall> {
        self.installs.values()
    }

    /// Registered project names in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.installs.keys().map(String::as_str)
    }

    /// Number of served projects.
    pub fn len(&self) -> usize {
        self.installs.len()
    }

    /// Whether no project is served.
    pub fn is_empty(&self) -> bool {
        self.installs.is_empty()
    }

    /// The pool of every served project store that is file-backed and
    /// writable, for the WAL checkpoint task and the session sweep.
    pub fn checkpoint_pools(&self) -> Vec<Arc<ConnectionPool>> {
        self.installs
            .values()
            .filter_map(|install| {
                let backend = install.runtime().backend();
                (backend.is_file_backed() && !backend.is_read_only()).then(|| backend.pool_arc())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::ProjectServing;
    use crate::KhiveRuntime;

    #[test]
    fn a_second_fill_is_refused_and_the_first_stays() {
        let runtime = KhiveRuntime::memory().unwrap();
        let first = Arc::new(ProjectServing::default());
        runtime.set_project_serving(Arc::clone(&first)).unwrap();
        let error = runtime
            .set_project_serving(Arc::new(ProjectServing::default()))
            .unwrap_err();
        assert!(error.to_string().contains("already recorded"), "{error}");
        assert!(Arc::ptr_eq(runtime.project_serving().unwrap(), &first));
    }

    #[test]
    fn a_clone_reads_the_same_directory() {
        let runtime = KhiveRuntime::memory().unwrap();
        let clone = runtime.clone();
        assert!(clone.project_serving().is_none());
        let serving = Arc::new(ProjectServing::default());
        runtime.set_project_serving(Arc::clone(&serving)).unwrap();
        assert!(Arc::ptr_eq(clone.project_serving().unwrap(), &serving));
        assert!(clone
            .set_project_serving(Arc::new(ProjectServing::default()))
            .is_err());
    }
}
