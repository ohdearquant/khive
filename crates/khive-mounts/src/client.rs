use std::{
    collections::BTreeSet,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use khive_runtime::{mount_config::MountConfig, mounted_verb::MountedVerb};
use khive_storage::SqlAccess;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{timeout, timeout_at, Instant},
};

use crate::{
    catalog,
    error::{Failure, MAX_FRAME},
    store,
};

const MAX_TOOLS: usize = 1024;

pub(crate) struct Client {
    sender: mpsc::Sender<Job>,
    task: JoinHandle<()>,
    timeout_ms: u64,
}
impl Drop for Client {
    fn drop(&mut self) {
        self.task.abort();
    }
}

enum Operation {
    Catalog,
    Invoke {
        definition: MountedVerb,
        arguments: Value,
        sql: Arc<dyn SqlAccess>,
    },
}
struct Job {
    operation: Operation,
    reply: oneshot::Sender<Result<Value, Failure>>,
    deadline: Instant,
    /// Set once writing the call's request begins. The caller reads it when
    /// its own deadline expires first.
    sent: Arc<AtomicBool>,
}

impl Job {
    fn into_ready(self) -> Option<Self> {
        let fence = CallFence {
            reply: &self.reply,
            deadline: self.deadline,
            sent: &self.sent,
        };
        match fence.check() {
            Ok(()) => Some(self),
            Err(error) => {
                let _ = self.reply.send(Err(error));
                None
            }
        }
    }
}

#[derive(Clone, Copy)]
struct CallFence<'a> {
    reply: &'a oneshot::Sender<Result<Value, Failure>>,
    deadline: Instant,
    sent: &'a AtomicBool,
}

impl CallFence<'_> {
    /// Mark the request sent, then check the fence. The mark comes first, so
    /// a caller whose deadline has passed and who reads it unmarked knows the
    /// check after it refuses the write.
    fn begin_send(self) -> Result<(), Failure> {
        self.sent.store(true, Ordering::SeqCst);
        self.check()
            .inspect_err(|_| self.sent.store(false, Ordering::SeqCst))
    }
    fn sent(self) -> bool {
        self.sent.load(Ordering::SeqCst)
    }
    fn check(self) -> Result<(), Failure> {
        if self.reply.is_closed() {
            Err(Failure::error("caller_cancelled"))
        } else if Instant::now() >= self.deadline {
            Err(Failure::timeout())
        } else {
            Ok(())
        }
    }
}

impl Client {
    pub async fn start(config: MountConfig) -> Result<Self, Failure> {
        let connection = Connection::start(&config).await?;
        let (sender, receiver) = mpsc::channel(32);
        let timeout_ms = config.timeout_ms;
        let task = tokio::spawn(supervise(config, connection, receiver));
        Ok(Self {
            sender,
            task,
            timeout_ms,
        })
    }
    async fn request(&self, operation: Operation) -> Result<Value, Failure> {
        let (reply, receiver) = oneshot::channel();
        let deadline = Instant::now() + Duration::from_millis(self.timeout_ms);
        let sent = Arc::new(AtomicBool::new(false));
        self.sender
            .try_send(Job {
                operation,
                reply,
                deadline,
                sent: Arc::clone(&sent),
            })
            .map_err(|_| Failure::error("mount_busy"))?;
        let sent = || sent.load(Ordering::SeqCst);
        timeout_at(deadline, receiver)
            .await
            .map_err(|_| Failure {
                sent: sent(),
                ..Failure::timeout()
            })?
            .map_err(|_| Failure {
                sent: sent(),
                ..Failure::error("mount_down")
            })?
    }
    pub async fn catalog(&self) -> Result<Vec<Value>, Failure> {
        let value = self.request(Operation::Catalog).await?;
        value.as_array().cloned().ok_or_else(Failure::malformed)
    }
    pub async fn invoke(
        &self,
        definition: MountedVerb,
        arguments: Value,
        sql: Arc<dyn SqlAccess>,
    ) -> Result<Value, Failure> {
        self.request(Operation::Invoke {
            definition,
            arguments,
            sql,
        })
        .await
    }
}

async fn supervise(config: MountConfig, connection: Connection, mut receiver: mpsc::Receiver<Job>) {
    let mut connection = Some(connection);
    let mut restarted = false;
    loop {
        let Some(current) = connection.as_mut() else {
            while let Some(job) = receiver.recv().await {
                let _ = job.reply.send(Err(Failure::error("mount_down")));
            }
            return;
        };
        let restart = tokio::select! {
            _ = current.child.wait() => true,
            job = receiver.recv() => {
                let Some(job) = job else { return };
                let Some(job) = job.into_ready() else { continue };
                let fence = CallFence { reply: &job.reply, deadline: job.deadline, sent: &job.sent };
                let result = timeout_at(job.deadline, current.perform(&config, job.operation, fence)).await.unwrap_or_else(|_| Err(Failure::timeout()));
                let result = result.map_err(|error| Failure { sent: error.sent || fence.sent(), ..error });
                let fatal = result.as_ref().err().is_some_and(|error| error.fatal);
                let _ = job.reply.send(result);
                fatal
            }
        };
        if restart {
            if let Some(mut old) = connection.take() {
                let _ = old.child.kill().await;
            }
            if !restarted {
                restarted = true;
                tracing::warn!(mount = %config.name, restart = 1, "mounted process restarting");
                connection = Connection::start(&config).await.ok();
            } else {
                tracing::warn!(mount = %config.name, reason = "mount_down", "mounted process exhausted its restart");
            }
        }
    }
}

struct Connection {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    sequence: u64,
}

impl Connection {
    async fn start(config: &MountConfig) -> Result<Self, Failure> {
        timeout(Duration::from_millis(config.timeout_ms), async {
            tracing::info!(mount = %config.name, credential = config.credential.as_deref(), "starting mounted source");
            let mut command = Command::new(&config.command);
            command.args(&config.args).env_clear().stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
            for name in config.env.iter().chain(config.credential.iter()) {
                if let Some(value) = std::env::var_os(name) { command.env(name, value); }
                else if config.credential.as_ref() == Some(name) { return Err(Failure::error("credential_unavailable")); }
            }
            let mut child = command.spawn().map_err(|_| Failure::error("mount_down"))?;
            let stdin = child.stdin.take().ok_or_else(Failure::io)?;
            let stdout = BufReader::new(child.stdout.take().ok_or_else(Failure::io)?);
            let mut connection = Self { child, stdin, stdout, sequence: 0 };
            let init = connection.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "khive-mounts", "version": env!("CARGO_PKG_VERSION")}}), None).await?;
            if !matches!(init.get("protocolVersion").and_then(Value::as_str), Some("2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25")) || !init.get("capabilities").is_some_and(Value::is_object) || !init.get("serverInfo").is_some_and(Value::is_object) {
                return Err(Failure::malformed());
            }
            connection.write(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), None).await?;
            Ok(connection)
        }).await.unwrap_or_else(|_| Err(Failure::timeout()))
    }
    async fn write(&mut self, value: &Value, fence: Option<CallFence<'_>>) -> Result<(), Failure> {
        let mut bytes = serde_json::to_vec(value).map_err(|_| Failure::malformed())?;
        if bytes.len() > MAX_FRAME {
            return Err(Failure::error("request_too_large"));
        }
        bytes.push(b'\n');
        if let Some(fence) = fence {
            fence.begin_send()?;
        }
        self.stdin
            .write_all(&bytes)
            .await
            .map_err(|_| Failure::io())?;
        self.stdin.flush().await.map_err(|_| Failure::io())
    }
    async fn read(&mut self) -> Result<Value, Failure> {
        let mut bytes = Vec::new();
        loop {
            let buffer = self.stdout.fill_buf().await.map_err(|_| Failure::io())?;
            if buffer.is_empty() {
                return Err(Failure::io());
            }
            let take = buffer
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(buffer.len(), |pos| pos + 1);
            if bytes.len() + take > MAX_FRAME {
                return Err(Failure::response_too_large());
            }
            bytes.extend_from_slice(&buffer[..take]);
            self.stdout.consume(take);
            if bytes.last() == Some(&b'\n') {
                break;
            }
        }
        serde_json::from_slice(&bytes).map_err(|_| Failure::malformed())
    }
    async fn rpc(
        &mut self,
        method: &str,
        params: Value,
        fence: Option<CallFence<'_>>,
    ) -> Result<Value, Failure> {
        self.sequence += 1;
        let id = self.sequence;
        self.write(
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            fence,
        )
        .await?;
        for _ in 0..128 {
            let reply = self.read().await?;
            if reply.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
                return Err(Failure::malformed());
            }
            if reply.get("id").is_none() && reply.get("method").and_then(Value::as_str).is_some() {
                continue;
            }
            if reply.get("id").and_then(Value::as_u64) != Some(id)
                || reply.get("method").is_some()
                || reply.get("result").is_some() == reply.get("error").is_some()
            {
                return Err(Failure::malformed());
            }
            if reply.get("error").is_some() {
                return Err(Failure::error("foreign_error"));
            }
            return reply.get("result").cloned().ok_or_else(Failure::malformed);
        }
        Err(Failure::malformed())
    }
    async fn catalog(&mut self) -> Result<Vec<Value>, Failure> {
        let mut tools = Vec::new();
        let mut cursor = None;
        let mut cursors = BTreeSet::new();
        for _ in 0..32 {
            let params = cursor
                .as_ref()
                .map_or(json!({}), |cursor| json!({"cursor": cursor}));
            let result = self.rpc("tools/list", params, None).await?;
            let page = result
                .get("tools")
                .and_then(Value::as_array)
                .ok_or_else(Failure::malformed)?;
            if tools.len() + page.len() > MAX_TOOLS {
                return Err(Failure::malformed());
            }
            tools.extend(page.iter().cloned());
            match result.get("nextCursor") {
                None => return Ok(tools),
                Some(Value::String(value))
                    if !value.is_empty() && cursors.insert(value.clone()) =>
                {
                    cursor = Some(value.clone())
                }
                _ => return Err(Failure::malformed()),
            }
        }
        Err(Failure::malformed())
    }
    async fn perform(
        &mut self,
        config: &MountConfig,
        operation: Operation,
        fence: CallFence<'_>,
    ) -> Result<Value, Failure> {
        let Operation::Invoke {
            definition,
            arguments,
            sql,
        } = operation
        else {
            return self.catalog().await.map(Value::Array);
        };
        if !catalog::validates(&definition.input_schema, &arguments) {
            return Err(Failure::error("invalid_arguments"));
        }
        // A refresh that fails keeps its own error: `catalog_drift` names a
        // changed or missing definition, not a server that could not answer.
        let published = self.catalog().await?;
        let mut selected = config.clone();
        selected.tools.retain(|tool| tool.name == definition.name);
        // A newly pinned identifier may be added by the operator without restarting this client.
        if selected.tools.is_empty() {
            selected
                .tools
                .push(khive_runtime::mount_config::MountToolConfig {
                    name: definition.name.clone(),
                    effect: definition.effect,
                });
        }
        let live = catalog::pin(&selected, &published, definition.generation)
            .map_err(|_| Failure::error("catalog_drift"))?;
        if live
            .first()
            .is_none_or(|tool| tool.digest != definition.digest)
        {
            return Err(Failure::error("catalog_drift"));
        }
        // A store the host cannot read keeps its own reason; only a stored
        // generation that moved is drift.
        let current = store::load(&sql, &config.name)
            .await
            .map_err(|_| Failure::error("catalog_unavailable"))?;
        if current.is_none_or(|(generation, _)| generation != definition.generation) {
            return Err(Failure::error("catalog_drift"));
        }
        fence.check()?;
        let result = self
            .rpc(
                "tools/call",
                json!({"name": definition.name, "arguments": arguments}),
                Some(fence),
            )
            .await?;
        let parsed: rmcp::model::CallToolResult =
            serde_json::from_value(result.clone()).map_err(|_| Failure::malformed())?;
        if parsed.is_error == Some(true) {
            return Err(Failure::error("foreign_error"));
        }
        if let Some(schema) = &definition.output_schema {
            if !result
                .get("structuredContent")
                .is_some_and(|value| catalog::validates(schema, value))
            {
                return Err(Failure::malformed());
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
