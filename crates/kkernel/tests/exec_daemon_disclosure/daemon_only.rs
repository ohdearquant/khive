//! ADR-049 Amendment 19. Stop each real client at the socket, after startup
//! but before a reply, so the descriptor check cannot pass on a dead process.
use super::*;
use khive_runtime::daemon::DaemonDispatch;
use std::fs;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout};

const STORE: [&str; 4] = [
    "fixture.db",
    "fixture.db-wal",
    "fixture.db-shm",
    "fixture.db-journal",
];

fn client(root: &TempDir, args: &[&str]) -> Command {
    let mut command = client_command(root, args);
    command
        .env("KHIVE_DAEMON_ONLY", "1")
        .env("KHIVE_DAEMON_STRICT", "0")
        .stderr(fs::File::create(root.path().join("client.log")).unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    command
}

fn no_local_writes(root: &TempDir, present: bool) {
    for name in STORE {
        let path = root.path().join(name);
        if present {
            assert_eq!(fs::read(path).unwrap(), b"sentinel");
        } else {
            assert!(!path.try_exists().unwrap(), "{path:?}");
        }
    }
    for entry in fs::read_dir(root.path()).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(
            matches!(name.as_str(), "khive.toml" | "s" | "client.log")
                || present && STORE.contains(&name.as_str()),
            "unexpected local file {name}"
        );
    }
}

async fn check_fds(root: &TempDir, child: &Child) {
    let pid = child.id().unwrap();
    let root = root.path().canonicalize().unwrap();
    #[cfg(target_os = "linux")]
    let files: Vec<_> = fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .map(|entry| fs::read_link(entry.unwrap().path()).unwrap())
        .collect();
    #[cfg(target_os = "macos")]
    let files: Vec<std::path::PathBuf> = {
        let listing = Command::new("/usr/sbin/lsof")
            .args(["-nP", "-a", "-p", &pid.to_string(), "-Fn"])
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert!(listing.status.success(), "{listing:?}");
        String::from_utf8(listing.stdout)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix('n').map(Into::into))
            .collect()
    };
    assert!(
        files.contains(&root.join("client.log")),
        "missing stderr in {files:?}"
    );
    for name in STORE {
        assert!(!files.contains(&root.join(name)), "client opened {name}");
    }
}

struct Client {
    child: Child,
    replies: Lines<BufReader<ChildStdout>>,
}

impl Client {
    async fn start(root: &TempDir, mcp: bool) -> Self {
        let args = if mcp {
            ["mcp", "--no-embed"]
        } else {
            ["exec", "stats()"]
        };
        let mut child = client(root, &args).spawn().unwrap();
        let replies = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut process = Self { child, replies };
        if mcp {
            process
                .write(json!({"id": 1, "method":"initialize", "params":{
                    "protocolVersion":"2025-06-18","capabilities":{},
                    "clientInfo":{"name":"client-only","version":"1"}
                }}))
                .await;
            let hello = process.read().await;
            assert!(
                hello["result"]["capabilities"]["tools"].is_object(),
                "{hello}"
            );
            process
                .write(json!({"method":"notifications/initialized"}))
                .await;
            process.request(2, json!({"ops":"stats()"})).await;
        }
        process
    }

    async fn write(&mut self, mut msg: Value) {
        msg["jsonrpc"] = json!("2.0");
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn request(&mut self, id: u64, arguments: Value) {
        self.write(json!({"id":id, "method":"tools/call",
            "params":{"name":"request","arguments":arguments}}))
            .await;
    }

    async fn read(&mut self) -> Value {
        let line = self
            .replies
            .next_line()
            .await
            .unwrap()
            .expect("client reply");
        serde_json::from_str(&line).unwrap()
    }

    async fn finish(mut self, success: bool) {
        drop(self.child.stdin.take());
        assert_eq!(self.child.wait().await.unwrap().success(), success);
        assert!(
            self.replies.next_line().await.unwrap().is_none(),
            "extra reply"
        );
    }
}

fn content(reply: &Value) -> Value {
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected MCP content: {reply}"));
    serde_json::from_str(text).unwrap()
}

async fn accept(
    listener: &UnixListener,
    mcp: bool,
) -> (tokio::net::UnixStream, DaemonRequestFrame) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let frame: DaemonRequestFrame =
        serde_json::from_slice(&read_frame(&mut socket).await.unwrap()).unwrap();
    assert!(!frame.probe_only && !frame.metrics_only && !frame.plan && !frame.save_response);
    assert_eq!(frame.from_wire, mcp);
    assert_eq!(frame.actor_id.as_deref(), Some("actor:exec-log"));
    assert!(!frame.config_id.is_empty());
    (socket, frame)
}

fn response(frame: DaemonRequestFrame, result: String) -> DaemonResponseFrame {
    DaemonResponseFrame {
        ok: true,
        result: Some(result),
        error: None,
        error_detail: None,
        namespace_mismatch: false,
        config_mismatch: false,
        served_config_id: Some(frame.config_id),
        version_mismatch: false,
        daemon_protocol_version: PROTOCOL_VERSION,
        metrics: None,
        request_id: frame.request_id,
    }
}

fn no_replay(listener: UnixListener) {
    let err = listener.into_std().unwrap().accept().unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
}

#[tokio::test]
async fn reads_only_through_socket() {
    // The test process owns the in-memory store. The child gets only its socket.
    let runtime = khive_runtime::KhiveRuntime::new(khive_runtime::RuntimeConfig {
        db_path: None,
        volume_lock_dir: None,
        actor_id: None,
        brain_profile: None,
        packs: vec!["kg".into()],
        ..khive_runtime::RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let server = khive_mcp::server::KhiveMcpServer::new(runtime).unwrap();
    for (mcp, present) in [(false, false), (true, false), (false, true), (true, true)] {
        tokio::time::timeout(WATCHDOG, async {
            let root = tempfile::tempdir().unwrap();
            if present {
                for name in STORE {
                    fs::write(root.path().join(name), b"sentinel").unwrap();
                }
            }
            let listener = UnixListener::bind(root.path().join("s")).unwrap();
            let mut process = Client::start(&root, mcp).await;
            let (mut socket, frame) = accept(&listener, mcp).await;
            assert_eq!(frame.ops, "stats()");
            check_fds(&root, &process.child).await;
            let result = server
                .dispatch(
                    frame.ops.clone(),
                    None,
                    None,
                    None,
                    None,
                    frame.from_wire,
                    None,
                )
                .await
                .unwrap();
            let expected: Value = serde_json::from_str(&result).unwrap();
            assert_eq!(expected["summary"]["succeeded"], 1, "{expected}");
            let reply = response(frame, result);
            write_frame(&mut socket, &serde_json::to_vec(&reply).unwrap())
                .await
                .unwrap();
            let returned = process.read().await;
            let actual = if mcp { content(&returned) } else { returned };
            assert_eq!(actual, expected);
            process.finish(true).await;
            no_replay(listener);
            no_local_writes(&root, present);
        })
        .await
        .expect("client must answer a storage read");
    }
}

#[tokio::test]
async fn unavailable_daemon_is_terminal_for_this_request() {
    tokio::time::timeout(WATCHDOG, async {
        let root = tempfile::tempdir().unwrap();
        for args in [vec!["exec", "stats()"], vec!["exec", "stats()", "--strict"]] {
            let output = client(&root, &args).output().await.unwrap();
            assert!(!output.status.success());
            let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(reply["error"]["code"], "daemon_unreachable", "{reply}");
            assert_eq!(reply["error"]["domain_disposition"], "not_committed");
            no_local_writes(&root, false);
        }
        let mut process = Client::start(&root, true).await;
        let reply = process.read().await;
        assert_eq!(reply["id"], 2);
        assert_eq!(
            reply["error"]["data"]["code"], "daemon_unreachable",
            "{reply}"
        );
        assert_eq!(
            reply["error"]["data"]["domain_disposition"],
            "not_committed"
        );
        process
            .request(3, json!({"ops":"bridge.diagnostics()"}))
            .await;
        let diagnostics = content(&process.read().await);
        assert_eq!(
            diagnostics["results"][0]["result"]["daemon_only"], true,
            "{diagnostics}"
        );
        for (id, args) in [
            (
                4,
                json!({"ops":"stats()", "save_to":root.path().join("saved")}),
            ),
            (5, json!({"ops":"stats()", "plan":true})),
            (6, json!({"ops":"bridge.share()"})),
        ] {
            process.request(id, args).await;
            let reply = process.read().await;
            assert_eq!(reply["id"], id);
            assert!(
                reply["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("KHIVE_DAEMON_ONLY"),
                "{reply}"
            );
        }
        no_local_writes(&root, false);
        assert!(!root.path().join("s").try_exists().unwrap());
        // A fresh request can use the socket without restarting the client.
        let listener = UnixListener::bind(root.path().join("s")).unwrap();
        process.request(7, json!({"ops":"stats()"})).await;
        let (socket, frame) = accept(&listener, true).await;
        assert_eq!(frame.ops, "stats()");
        drop(socket);
        let lost = process.read().await;
        assert_eq!(lost["id"], 7);
        assert_eq!(
            lost["error"]["data"]["domain_disposition"], "unknown",
            "{lost}"
        );
        process.finish(true).await;
        no_replay(listener);
        no_local_writes(&root, false);
    })
    .await
    .expect("no recovery loop");
}

async fn exec_exchange(
    mode: Option<&str>,
    strict: bool,
    public: Value,
    edit: impl FnOnce(&mut DaemonResponseFrame),
    success: bool,
) -> Vec<u8> {
    tokio::time::timeout(WATCHDOG, async {
        let root = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(root.path().join("s")).unwrap();
        let mut command = client(&root, &["exec", "[stats(), stats()]"]);
        if let Some(mode) = mode {
            command.env("KHIVE_DAEMON_ONLY", mode);
        } else {
            command.env_remove("KHIVE_DAEMON_ONLY");
        }
        if strict {
            command.arg("--strict");
        }
        let child = command.spawn().unwrap();
        let (mut socket, frame) = accept(&listener, false).await;
        let mut reply = response(frame, public.to_string());
        edit(&mut reply);
        write_frame(&mut socket, &serde_json::to_vec(&reply).unwrap())
            .await
            .unwrap();
        drop(socket);
        let output = child.wait_with_output().await.unwrap();
        assert_eq!(
            output.status.success(),
            success,
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        no_replay(listener);
        no_local_writes(&root, false);
        output.stdout
    })
    .await
    .expect("one exchange, no retry")
}

#[tokio::test]
async fn identity_and_protocol_fail_closed() {
    for (code, disposition) in [
        ("namespace_mismatch", "not_committed"),
        ("config_mismatch", "not_committed"),
        ("invalid_daemon_response", "unknown"),
        ("version_mismatch", "unknown"),
    ] {
        let bytes = exec_exchange(
            Some("1"),
            false,
            json!({"wrong":"store"}),
            |reply| match code {
                "version_mismatch" => reply.daemon_protocol_version += 1,
                "invalid_daemon_response" => reply.served_config_id = None,
                _ => {
                    reply.ok = false;
                    reply.result = None;
                    reply.namespace_mismatch = code == "namespace_mismatch";
                    reply.config_mismatch = !reply.namespace_mismatch;
                }
            },
            false,
        )
        .await;
        let result: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result["error"]["code"], code, "{result}");
        assert_eq!(result["error"]["domain_disposition"], disposition);
    }
    for missing_result in [true, false] {
        let bytes = exec_exchange(
            Some("1"),
            false,
            json!({"wrong":"request"}),
            |reply| {
                if missing_result {
                    reply.result = None;
                } else {
                    reply.request_id = Some(42);
                }
            },
            false,
        )
        .await;
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["error"]["code"], "invalid_daemon_response");
        assert_eq!(reply["error"]["domain_disposition"], "unknown");
    }
}

#[tokio::test]
async fn mixed_batch_exit_and_legacy_bytes() {
    let mixed = |error: Value| {
        json!({"results":[
        {"ok":true,"result":{"domain_disposition":"unknown"}},
        {"ok":false, "error":error}
    ],"summary":{"total":2,"succeeded":1,"failed":1}})
    };
    for strict in [false, true] {
        let ordinary = mixed(json!({"domain_disposition":"not_committed"}));
        let baseline = exec_exchange(None, strict, ordinary.clone(), |_| {}, !strict).await;
        for mode in ["0", "1"] {
            assert_eq!(
                exec_exchange(Some(mode), strict, ordinary.clone(), |_| {}, !strict).await,
                baseline
            );
        }
        for error in [
            json!({"domain_disposition":"unknown"}),
            json!({"code":"daemon_unreachable"}),
        ] {
            let reply = mixed(error);
            exec_exchange(Some("1"), strict, reply, |_| {}, false).await;
        }
    }
}

#[tokio::test]
async fn a_reply_that_is_not_an_envelope_fails_the_exit() {
    // Raw text, JSON scalars, null, a malformed reply and an object without a
    // results list and summary counts cannot say their outcome.
    for result in [
        "| status |\n| --- |\n| ok |",
        "\"ok\"",
        "null",
        "42",
        "{\"results\":",
        "{}",
        "{\"results\":\"x\",\"summary\":{\"succeeded\":1,\"failed\":0}}",
        "{\"results\":[]}",
        "{\"results\":[],\"summary\":{\"succeeded\":\"1\",\"failed\":0}}",
    ] {
        exec_exchange(
            Some("1"),
            false,
            json!(null),
            |reply| reply.result = Some(result.to_owned()),
            false,
        )
        .await;
        // Outside daemon-only the same reply keeps the existing exit.
        exec_exchange(
            None,
            false,
            json!(null),
            |reply| reply.result = Some(result.to_owned()),
            true,
        )
        .await;
    }
    // A table rendered inside a JSON envelope is an ordinary reply.
    let table = json!({"results":[{"ok":true,"result":"| status |\n| --- |\n| ok |"}],
        "summary":{"total":1,"succeeded":1,"failed":0}});
    exec_exchange(Some("1"), false, table, |_| {}, true).await;
    // Beside a rendered table, an entry with an unknown outcome still fails the exit.
    let unknown = json!({"results":[
        {"ok":true,"result":"| status |"},
        {"ok":false,"error":{"domain_disposition":"unknown"}}
    ],"summary":{"total":2,"succeeded":1,"failed":1}});
    exec_exchange(Some("1"), false, unknown, |_| {}, false).await;
}

#[tokio::test]
async fn refuses_local_options_before_file_access() {
    tokio::time::timeout(WATCHDOG, async {
        let root = tempfile::tempdir().unwrap();
        for args in [
            vec!["exec", "--ops-file", "missing.jsonl"],
            vec!["exec", "stats()", "--plan"],
            vec!["exec", "stats()", "--db", ":memory:"],
            vec!["exec", "bridge.share()"],
            vec!["exec", "stats()", "--save-file", "saved"],
        ] {
            let output = client(&root, &args).output().await.unwrap();
            assert!(!output.status.success());
            let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(
                reply["error"]["domain_disposition"], "not_committed",
                "{reply}"
            );
            assert!(reply.to_string().contains("KHIVE_DAEMON_ONLY"));
        }
        for args in [
            vec!["mcp", "--read-only"],
            vec!["mcp", "--daemon"],
            vec!["mcp", "--db", ":memory:"],
            vec!["mcp", "--transport", "http"],
        ] {
            let output = client(&root, &args).output().await.unwrap();
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("KHIVE_DAEMON_ONLY"));
        }
        for (name, value) in [("KHIVE_NO_DAEMON", "1"), ("KHIVE_DAEMON_ONLY", "invalid")] {
            let output = client(&root, &["exec", "stats()"])
                .env(name, value)
                .output()
                .await
                .unwrap();
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("KHIVE_DAEMON_ONLY"));
        }
        no_local_writes(&root, false);
    })
    .await
    .expect("startup refusal");
}
