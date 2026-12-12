//! Opt-in, host-owned polling of the existing canonical workspace mirror pass.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use khive_runtime::resource_admission::{wait_until_not_quiet, JobOutcome, TrackedJob, WorkClass};
use khive_runtime::{BackendId, KhiveRuntime, NamespaceToken, RuntimeError, VerbRegistry};

use crate::config::ConfiguredWorkspaceMirror;
use crate::mirror::{mirror_directory_once, FileCommitState};
use crate::WorkspaceMirrorConfig;

/// One instance-owned preparation claim, shared through the Workspace pack host state.
pub struct WorkspaceMirrorHost {
    runtime: KhiveRuntime,
    starting: AtomicBool,
}

struct Starting<'a>(&'a AtomicBool);

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl WorkspaceMirrorHost {
    pub(crate) fn new(runtime: KhiveRuntime) -> Self {
        Self {
            runtime,
            starting: AtomicBool::new(false),
        }
    }

    /// Prepare at most once, after the host admits persistent background work.
    /// Disabled or refused preparation does not consume the claim. A returned
    /// service consumes it even if its caller never runs or later stops it.
    pub fn prepare(&self) -> Result<Option<WorkspaceMirrorService>, RuntimeError> {
        if self.runtime.is_read_only()
            || self
                .starting
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return Ok(None);
        }
        let starting = Starting(&self.starting);
        let Some(configured) = WorkspaceMirrorConfig::configured()
            .map_err(|error| RuntimeError::InvalidInput(error.to_string()))?
        else {
            return Ok(None);
        };
        if self.runtime.backend_id().as_str() != BackendId::MAIN {
            return Err(RuntimeError::InvalidInput(
                "workspace mirror requires main backend".into(),
            ));
        }
        if tokio::time::Instant::now()
            .checked_add(configured.files.poll_interval())
            .is_none()
        {
            return Err(RuntimeError::InvalidInput(
                "workspace mirror poll interval exceeds the timer range".into(),
            ));
        }
        let token = self.runtime.authorize(configured.namespace.clone())?;
        let service = WorkspaceMirrorService {
            // background_view removes installed canonical hooks. Keep the real
            // runtime; the serving host owns and drains this service's lifetime.
            runtime: self.runtime.clone(),
            token,
            configured: Arc::new(configured),
        };
        std::mem::forget(starting);
        Ok(Some(service))
    }
}

/// A prepared mirror loop. Its host must retain and drain the running task.
pub struct WorkspaceMirrorService {
    runtime: KhiveRuntime,
    token: NamespaceToken,
    configured: Arc<ConfiguredWorkspaceMirror>,
}

impl WorkspaceMirrorService {
    /// Run an immediate pass, then wait one interval after each settled pass.
    /// Delayed passes never overlap or replay missed intervals.
    /// Shutdown cancels admission and unstarted work. An already started pass
    /// settles before this future returns; no in-flight write is abandoned.
    pub async fn run(self, registry: VerbRegistry, shutdown: impl Future<Output = ()> + Send) {
        let domain = self.runtime.background_domain();
        let executor = tokio::runtime::Handle::current();
        let mut next_poll: Option<tokio::time::Instant> = None;
        tokio::pin!(shutdown);
        loop {
            if let Some(next) = next_poll {
                tokio::select! {
                    biased;
                    _ = &mut shutdown => break,
                    _ = domain.closed() => break,
                    _ = tokio::time::sleep_until(next) => {},
                }
            }
            tokio::select! {
                biased;
                _ = &mut shutdown => break,
                _ = domain.closed() => break,
                _ = wait_until_not_quiet() => {},
            }
            let tracking = TrackedJob::register("workspace.mirror_pass");
            let admitted = tokio::select! {
                biased;
                _ = &mut shutdown => break,
                _ = domain.closed() => break,
                result = domain.admit(WorkClass::Maintenance, &tracking) => match result {
                    Ok(admitted) => admitted,
                    Err(_) => break,
                },
            };
            // Capacity may have been held by another job while quiet was requested.
            tokio::select! {
                biased;
                _ = &mut shutdown => break,
                _ = domain.closed() => break,
                _ = wait_until_not_quiet() => {},
            }
            let runtime = self.runtime.clone();
            let registry = registry.clone();
            let token = self.token.clone();
            let configured = self.configured.clone();
            let first_pass = next_poll.is_none();
            let executor = executor.clone();
            let job = match admitted.spawn_blocking(
                move || -> Result<_, crate::WorkspaceMirrorConfigError> {
                    if first_pass {
                        configured.ensure_root_readable()?;
                    }
                    Ok(executor.block_on(mirror_directory_once(
                        &runtime,
                        &registry,
                        &token,
                        &configured.root,
                        &configured.files,
                    )))
                },
            ) {
                Ok(job) => job,
                Err(_) => {
                    tracing::warn!("workspace mirror blocking admission failed");
                    break;
                }
            };
            admitted.no_telemetry();
            let joined = job.join();
            tokio::pin!(joined);
            let (outcome, stopping) = tokio::select! {
                biased;
                _ = &mut shutdown => {
                    admitted.request_cancel();
                    (joined.await, true)
                },
                _ = domain.closed() => {
                    admitted.request_cancel();
                    (joined.await, true)
                },
                result = &mut joined => (result, false),
            };
            match outcome {
                Ok(JobOutcome::Completed(Ok(Ok(summary)))) => {
                    tracing::debug!(
                        committed = summary.committed,
                        unchanged = summary.unchanged,
                        "workspace mirror pass settled"
                    );
                }
                Ok(JobOutcome::Completed(Ok(Err(error)))) => {
                    let current_file_state = match error.commit_state {
                        FileCommitState::NotAttempted => "not_attempted",
                        FileCommitState::Unconfirmed => "unconfirmed",
                        FileCommitState::Committed(_) => "committed",
                    };
                    // Never log filesystem paths, document text, or native error payloads.
                    tracing::warn!(
                        committed = error.progress.committed,
                        current_file_state,
                        "workspace mirror pass failed; the next pass retries current files"
                    );
                }
                Ok(JobOutcome::Completed(Err(error))) => {
                    tracing::warn!(error = %error, "workspace mirror disabled: root is unreadable");
                    break;
                }
                Ok(JobOutcome::Cancelled) => break,
                _ => {
                    tracing::warn!("workspace mirror background worker did not complete");
                    break;
                }
            }
            if stopping {
                break;
            }
            let Some(next) =
                tokio::time::Instant::now().checked_add(self.configured.files.poll_interval())
            else {
                tracing::warn!("workspace mirror stopped: poll interval exceeds timer range");
                break;
            };
            next_poll = Some(next);
        }
    }
}

#[cfg(test)]
mod tests;
