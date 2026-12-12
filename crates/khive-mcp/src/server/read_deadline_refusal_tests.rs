//! A read refused because its read deadline passed names that deadline in its per-op entry;
//! every other refusal keeps its entry as it was. Under the serial ops-file policy each op
//! gets a read deadline of its own (ADR-099 Amendment 8); every other request keeps one.

use std::time::Duration;

use super::batch_types::ParsedDispatchPolicy;
use super::{DispatchFailure, KhiveMcpServer};
use crate::tools::request::RequestParams;
use khive_request::TypedJsonOp;
use khive_runtime::{
    HandlerDef, NamespaceToken, PackRuntime, RuntimeError, VerbCategory, VerbRegistry,
    VerbRegistryBuilder, Visibility,
};
use khive_storage::StorageError;
use khive_types::Pack;
use serde_json::{json, Value};

#[derive(Clone, Copy)]
enum Mode {
    Timeout,
    Other,
}

struct DeadlineFixture(Mode);

impl Pack for DeadlineFixture {
    const NAME: &'static str = "deadline_fixture";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &[HandlerDef {
        name: "deadline_fixture.read",
        description: "refuse as a storage read does",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    }];
}

#[async_trait::async_trait]
impl PackRuntime for DeadlineFixture {
    fn name(&self) -> &str {
        <Self as Pack>::NAME
    }
    fn note_kinds(&self) -> &'static [&'static str] {
        <Self as Pack>::NOTE_KINDS
    }
    fn entity_kinds(&self) -> &'static [&'static str] {
        <Self as Pack>::ENTITY_KINDS
    }
    fn handlers(&self) -> &'static [HandlerDef] {
        <Self as Pack>::HANDLERS
    }

    async fn dispatch(
        &self,
        _verb: &str,
        _params: Value,
        _registry: &VerbRegistry,
        _token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        Err(match self.0 {
            Mode::Timeout => RuntimeError::Storage(StorageError::Timeout {
                operation: "query_entities_after".into(),
            }),
            Mode::Other => RuntimeError::InvalidInput("node must be a non-empty string".into()),
        })
    }
}

/// The per-op entry for the fixture's refusal, built where the dispatch runs.
async fn entry(mode: Mode) -> Value {
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("lambda:deadline-fixture".into()));
    builder.with_default_namespace("lambda:deadline-fixture");
    builder.register(DeadlineFixture(mode));
    let registry = builder.build().unwrap();
    let error = registry
        .dispatch_with_disposition("deadline_fixture.read", json!({}), None)
        .await
        .expect_err("fixture must refuse");
    DispatchFailure::from_dispatch("deadline_fixture.read", error).into_entry()
}

const MAX: u64 = khive_storage::request_context::MAX_REQUEST_READ_TIMEOUT_SECS;

#[tokio::test]
async fn a_read_stopped_by_its_deadline_names_it() {
    let plain = entry(Mode::Timeout).await;
    let message = plain["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("query_entities_after"), "{plain}");
    assert!(!message.contains("read deadline"), "{plain}");
    assert!(
        plain["error"].get("read_deadline_secs").is_none(),
        "{plain}"
    );

    let named = khive_storage::scope_request_read_ceiling(
        Duration::ZERO,
        Duration::ZERO,
        entry(Mode::Timeout),
    )
    .await;
    assert_eq!(
        named["error"]["message"],
        format!(
            "{message}: the read deadline of 0 s passed while this read was running; \
             KHIVE_REQUEST_READ_TIMEOUT_SECS sets it, from 1 to {MAX} s"
        ),
        "{named}"
    );
    assert_eq!(named["error"]["read_deadline_secs"], 0, "{named}");
    // Only the message and the seconds change: kind, code, disposition and the rest stay.
    let mut rest = named.clone();
    rest["error"]["message"] = plain["error"]["message"].clone();
    rest["error"]
        .as_object_mut()
        .unwrap()
        .remove("read_deadline_secs");
    assert_eq!(rest, plain);
}

#[tokio::test(start_paused = true)]
async fn a_deadline_widened_for_a_wait_says_so() {
    let plain = entry(Mode::Timeout).await;
    let message = plain["error"]["message"].as_str().unwrap().to_owned();
    let named = khive_storage::scope_request_read_ceiling(
        Duration::from_secs(30),
        Duration::from_secs(65),
        async {
            tokio::time::advance(Duration::from_secs(65)).await;
            entry(Mode::Timeout).await
        },
    )
    .await;
    assert_eq!(
        named["error"]["message"],
        format!(
            "{message}: the read deadline of 65 s passed while this read was running; it is \
             the KHIVE_REQUEST_READ_TIMEOUT_SECS setting of 30 s (1 to {MAX} s), widened for a \
             comm.inbox wait"
        ),
        "{named}"
    );
    assert_eq!(named["error"]["read_deadline_secs"], 65, "{named}");
}

#[tokio::test]
async fn every_other_refusal_keeps_its_entry() {
    let timeout = entry(Mode::Timeout).await;
    let other = entry(Mode::Other).await;
    let minute = Duration::from_secs(60);
    // A ceiling that has not passed.
    assert_eq!(
        khive_storage::scope_request_read_ceiling(minute, minute, entry(Mode::Timeout)).await,
        timeout
    );
    // A shorter budget inside the ceiling passed, not the ceiling.
    assert_eq!(
        khive_storage::scope_request_read_ceiling(
            minute,
            minute,
            khive_storage::scope_request_read_deadline(Duration::ZERO, entry(Mode::Timeout)),
        )
        .await,
        timeout
    );
    // A refusal that is not a storage timeout, under a passed ceiling.
    assert_eq!(
        khive_storage::scope_request_read_ceiling(
            Duration::ZERO,
            Duration::ZERO,
            entry(Mode::Other)
        )
        .await,
        other
    );
}

/// A read that takes `ms` milliseconds, refused as a storage read is when the request's
/// read context stops first.
struct SlowRead;

impl Pack for SlowRead {
    const NAME: &'static str = "slow_read";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &[HandlerDef {
        name: "slow_read.read",
        description: "read for ms milliseconds unless the read deadline passes first",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    }];
}

#[async_trait::async_trait]
impl PackRuntime for SlowRead {
    fn name(&self) -> &str {
        <Self as Pack>::NAME
    }
    fn note_kinds(&self) -> &'static [&'static str] {
        <Self as Pack>::NOTE_KINDS
    }
    fn entity_kinds(&self) -> &'static [&'static str] {
        <Self as Pack>::ENTITY_KINDS
    }
    fn handlers(&self) -> &'static [HandlerDef] {
        <Self as Pack>::HANDLERS
    }

    async fn dispatch(
        &self,
        _verb: &str,
        params: Value,
        _registry: &VerbRegistry,
        _token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let ms = params["ms"].as_u64().unwrap_or(0);
        let context = khive_storage::capture_request_read_context();
        tokio::select! {
            biased;
            _ = context.wait_for_stop() => Err(RuntimeError::Storage(StorageError::Timeout {
                operation: "slow_read".into(),
            })),
            _ = tokio::time::sleep(Duration::from_millis(ms)) => Ok(json!({ "read_ms": ms })),
        }
    }
}

fn slow_server() -> KhiveMcpServer {
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("lambda:deadline-fixture".into()));
    builder.with_default_namespace("lambda:deadline-fixture");
    builder.register(SlowRead);
    KhiveMcpServer::from_registry(builder.build().expect("test registry"))
}

fn slow_ops(ms: &[u64]) -> Vec<TypedJsonOp> {
    ms.iter()
        .map(|ms| {
            let Value::Object(args) = json!({ "ms": ms }) else {
                unreachable!()
            };
            TypedJsonOp {
                tool: "slow_read.read".into(),
                args,
            }
        })
        .collect()
}

const SETTING: Duration = Duration::from_secs(3);

/// The results of one ops-file chunk of reads taking `ms` each, under `policy`, with a read
/// timeout setting of three seconds.
async fn chunk(policy: ParsedDispatchPolicy, ms: &[u64]) -> Vec<Value> {
    let response = slow_server()
        .dispatch_typed_json_batch_local_for_exec_with_policy(
            slow_ops(ms),
            Some("verbose".into()),
            Some("json".into()),
            policy,
            SETTING,
        )
        .await
        .expect("chunk dispatch");
    let response: Value = serde_json::from_str(&response).expect("response JSON");
    response["results"].as_array().expect("results").clone()
}

/// Whether each entry succeeded, and the deadline seconds a refused one names.
fn outcomes(results: &[Value]) -> Vec<Result<(), Value>> {
    results
        .iter()
        .map(|entry| {
            if entry["ok"] == json!(true) {
                Ok(())
            } else {
                let message = entry["error"]["message"].as_str().unwrap_or_default();
                assert!(
                    message.contains("slow_read") && message.contains("read deadline of"),
                    "a refusal names the read and its deadline: {entry}"
                );
                Err(entry["error"]["read_deadline_secs"].clone())
            }
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn under_serial_each_op_gets_a_deadline_of_its_own() {
    // Three two-second reads under a three-second setting: each finishes inside its own
    // deadline, where one deadline for the chunk would pass during the second.
    let results = chunk(ParsedDispatchPolicy::serial(false), &[2_000, 2_000, 2_000]).await;
    let all_ok: Vec<Result<(), Value>> = vec![Ok(()); 3];
    assert_eq!(outcomes(&results), all_ok, "{results:?}");
}

#[tokio::test(start_paused = true)]
async fn under_serial_a_refused_op_fails_alone() {
    let results = chunk(ParsedDispatchPolicy::serial(false), &[2_000, 4_000, 2_000]).await;
    assert_eq!(
        outcomes(&results),
        [Ok(()), Err(json!(3)), Ok(())],
        "the four-second read is refused at its own 3 s deadline, and the next starts with a \
         full one: {results:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn without_serial_a_chunk_keeps_one_deadline() {
    // Nine two-second reads, at most eight at a time: the ninth starts when the first eight
    // end, at two seconds, and is still running when the chunk's one deadline passes at three.
    let results = chunk(ParsedDispatchPolicy::bounded_parallel(false), &[2_000; 9]).await;
    let mut expected = vec![Ok(()); 8];
    expected.push(Err(json!(3)));
    assert_eq!(outcomes(&results), expected, "{results:?}");
}

#[tokio::test(start_paused = true)]
async fn an_inline_batch_keeps_one_deadline() {
    // The inline request path reads the process's setting; scale the reads to it.
    let setting_ms = u64::try_from(super::bridge::request_read_timeout().as_millis())
        .expect("setting fits in u64");
    let read_ms = setting_ms * 2 / 3;
    let ops = format!(
        "[{}]",
        vec![format!("slow_read.read(ms={read_ms})"); 9].join(", ")
    );
    let response = slow_server()
        .dispatch_request_local(RequestParams {
            ops,
            presentation: Some("verbose".into()),
            format: Some("json".into()),
            ..RequestParams::default()
        })
        .await
        .expect("inline dispatch");
    let response: Value = serde_json::from_str(&response).expect("response JSON");
    let results = response["results"].as_array().expect("results");
    let mut expected = vec![Ok(()); 8];
    expected.push(Err(json!(setting_ms / 1_000)));
    assert_eq!(outcomes(results), expected, "{results:?}");
}
