//! A read refused because the request's own read deadline passed names that deadline in its
//! per-op entry; every other refusal keeps its entry as it was.

use std::time::Duration;

use super::DispatchFailure;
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

#[tokio::test]
async fn a_read_stopped_by_the_requests_deadline_names_it() {
    let plain = entry(Mode::Timeout).await;
    let message = plain["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("query_entities_after"), "{plain}");
    assert!(!message.contains("read deadline"), "{plain}");
    assert!(
        plain["error"].get("read_deadline_secs").is_none(),
        "{plain}"
    );

    let named =
        khive_storage::scope_request_read_ceiling(Duration::ZERO, entry(Mode::Timeout)).await;
    assert_eq!(
        named["error"]["message"],
        format!(
            "{message}: the request's read deadline of 0 s passed while this read was running; \
             KHIVE_REQUEST_READ_TIMEOUT_SECS sets it, from 1 to {} s",
            khive_storage::request_context::MAX_REQUEST_READ_TIMEOUT_SECS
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

#[tokio::test]
async fn every_other_refusal_keeps_its_entry() {
    let timeout = entry(Mode::Timeout).await;
    let other = entry(Mode::Other).await;
    // A ceiling that has not passed.
    assert_eq!(
        khive_storage::scope_request_read_ceiling(Duration::from_secs(60), entry(Mode::Timeout))
            .await,
        timeout
    );
    // A shorter budget inside the ceiling passed, not the ceiling.
    assert_eq!(
        khive_storage::scope_request_read_ceiling(
            Duration::from_secs(60),
            khive_storage::scope_request_read_deadline(Duration::ZERO, entry(Mode::Timeout)),
        )
        .await,
        timeout
    );
    // A refusal that is not a storage timeout, under a passed ceiling.
    assert_eq!(
        khive_storage::scope_request_read_ceiling(Duration::ZERO, entry(Mode::Other)).await,
        other
    );
}
