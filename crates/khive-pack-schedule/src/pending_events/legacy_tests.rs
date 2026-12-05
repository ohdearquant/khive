use super::dispatch::{creator_provenance_statement, dispatch_action};
use super::drain::run_pending_events_on_with_lease;
use super::reclaim::{
    finalize_corrupt_receipt, finalize_expired_firing_event, requeue_legacy_claim,
};
use super::recurrence::INVALID_MONTHLY_ANCHOR;
use super::run_pending_events_with_replay as run_pending_events_on;
use super::*;

use khive_runtime::{Gate, GateDecision, GateError, GateRequest, RuntimeConfig};
use khive_storage::event::EventFilter;
use khive_storage::types::PageRequest;
use khive_types::{Details, HandlerDef, KhiveError, VerbCategory, Visibility};
use tempfile::TempDir;

#[derive(Debug)]
struct DenyCommSendGate;

impl Gate for DenyCommSendGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb == "comm.send" {
            Ok(GateDecision::deny(
                "comm.send denied by delivery-failure test",
            ))
        } else {
            Ok(GateDecision::allow())
        }
    }
}

#[derive(Debug)]
struct DenyCreatorCreateGate;

impl Gate for DenyCreatorCreateGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb == "create" && request.actor.id == "lambda:schedule-owner" {
            Ok(GateDecision::deny(
                "creator is not authorized to replay create",
            ))
        } else {
            Ok(GateDecision::allow())
        }
    }
}

#[derive(Debug)]
struct DenyAttackerCreateGate;

impl Gate for DenyAttackerCreateGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb == "create" && request.actor.id == "lambda:schedule-attacker" {
            Ok(GateDecision::deny(
                "attacker is not authorized to replay create",
            ))
        } else {
            Ok(GateDecision::allow())
        }
    }
}

#[derive(Debug, Default)]
struct CaptureReplayIdentityGate {
    creates: std::sync::Mutex<Vec<(String, String, String)>>,
}

impl Gate for CaptureReplayIdentityGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb == "create" {
            self.creates.lock().expect("capture lock").push((
                request.actor.kind.clone(),
                request.actor.id.clone(),
                request.namespace.as_str().to_string(),
            ));
        }
        Ok(GateDecision::allow())
    }
}

#[derive(Default)]
struct AsyncBlockingSideEffectState {
    invocations: std::sync::atomic::AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

struct ReleaseAsyncBlockingVerbOnDrop(std::sync::Arc<AsyncBlockingSideEffectState>);

impl Drop for ReleaseAsyncBlockingVerbOnDrop {
    fn drop(&mut self) {
        self.0.release.notify_one();
    }
}

struct AsyncBlockingSideEffectPack {
    runtime: KhiveRuntime,
    marker: String,
    state: std::sync::Arc<AsyncBlockingSideEffectState>,
}

impl khive_types::Pack for AsyncBlockingSideEffectPack {
    const NAME: &'static str = "test";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &[HandlerDef {
        name: "test.async_blocking_side_effect",
        description: "wait asynchronously, then commit one marker",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    }];
}

#[async_trait::async_trait]
impl khive_runtime::PackRuntime for AsyncBlockingSideEffectPack {
    fn name(&self) -> &str {
        <Self as khive_types::Pack>::NAME
    }

    fn note_kinds(&self) -> &'static [&'static str] {
        <Self as khive_types::Pack>::NOTE_KINDS
    }

    fn entity_kinds(&self) -> &'static [&'static str] {
        <Self as khive_types::Pack>::ENTITY_KINDS
    }

    fn handlers(&self) -> &'static [HandlerDef] {
        <Self as khive_types::Pack>::HANDLERS
    }

    async fn dispatch(
        &self,
        verb: &str,
        _params: Value,
        _registry: &khive_runtime::VerbRegistry,
        token: &khive_runtime::NamespaceToken,
    ) -> std::result::Result<Value, khive_runtime::RuntimeError> {
        debug_assert_eq!(verb, "test.async_blocking_side_effect");
        self.state
            .invocations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.state.entered.notify_one();
        self.state.release.notified().await;
        let note = self
            .runtime
            .create_note(token, "observation", None, &self.marker, None, None, vec![])
            .await?;
        Ok(json!({"id": note.id}))
    }
}

#[derive(Debug, Default)]
struct FailFirstCreateGate {
    invocations: std::sync::atomic::AtomicUsize,
}

impl Gate for FailFirstCreateGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb == "create" {
            let attempt = self
                .invocations
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if attempt == 0 {
                return Ok(GateDecision::deny("first scheduled create fails"));
            }
        }
        Ok(GateDecision::allow())
    }
}

struct AmbiguousSideEffectPack {
    runtime: KhiveRuntime,
    marker: String,
    outbound_id: uuid::Uuid,
    invocations: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

struct OrdinaryHandlerFailurePack {
    invocations: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[derive(Debug)]
struct DenyOrdinaryHandlerFailureGate {
    checks: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Gate for DenyOrdinaryHandlerFailureGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb == "test.ordinary_handler_failure" {
            self.checks
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(GateDecision::deny(
                "scheduled action refused before dispatch",
            ))
        } else {
            Ok(GateDecision::allow())
        }
    }
}

impl khive_types::Pack for OrdinaryHandlerFailurePack {
    const NAME: &'static str = "test";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &[HandlerDef {
        name: "test.ordinary_handler_failure",
        description: "return an ordinary error after handler admission",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    }];
}

#[async_trait::async_trait]
impl khive_runtime::PackRuntime for OrdinaryHandlerFailurePack {
    fn name(&self) -> &str {
        <Self as khive_types::Pack>::NAME
    }

    fn note_kinds(&self) -> &'static [&'static str] {
        <Self as khive_types::Pack>::NOTE_KINDS
    }

    fn entity_kinds(&self) -> &'static [&'static str] {
        <Self as khive_types::Pack>::ENTITY_KINDS
    }

    fn handlers(&self) -> &'static [HandlerDef] {
        <Self as khive_types::Pack>::HANDLERS
    }

    async fn dispatch(
        &self,
        verb: &str,
        _params: Value,
        _registry: &khive_runtime::VerbRegistry,
        _token: &khive_runtime::NamespaceToken,
    ) -> std::result::Result<Value, khive_runtime::RuntimeError> {
        debug_assert_eq!(verb, "test.ordinary_handler_failure");
        self.invocations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(khive_runtime::RuntimeError::Internal(
            "handler returned an ordinary error".into(),
        ))
    }
}

impl khive_types::Pack for AmbiguousSideEffectPack {
    const NAME: &'static str = "test";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &[HandlerDef {
        name: "test.ambiguous_side_effect",
        description: "commit a marker, then return a side_effects_unknown error",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[],
    }];
}

#[async_trait::async_trait]
impl khive_runtime::PackRuntime for AmbiguousSideEffectPack {
    fn name(&self) -> &str {
        <Self as khive_types::Pack>::NAME
    }

    fn note_kinds(&self) -> &'static [&'static str] {
        <Self as khive_types::Pack>::NOTE_KINDS
    }

    fn entity_kinds(&self) -> &'static [&'static str] {
        <Self as khive_types::Pack>::ENTITY_KINDS
    }

    fn handlers(&self) -> &'static [HandlerDef] {
        <Self as khive_types::Pack>::HANDLERS
    }

    async fn dispatch(
        &self,
        _verb: &str,
        _params: Value,
        _registry: &khive_runtime::VerbRegistry,
        token: &khive_runtime::NamespaceToken,
    ) -> std::result::Result<Value, khive_runtime::RuntimeError> {
        self.invocations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.runtime
            .create_note(token, "observation", None, &self.marker, None, None, vec![])
            .await?;
        Err(khive_runtime::RuntimeError::Khive(
            KhiveError::conflict(format!(
                "dual_write delivery outcome is uncertain (side_effects_unknown); \
                     call comm.delivered(id=\"{}\") before retrying",
                self.outbound_id
            ))
            .with_details(Details::new_owned([(
                "outbound_id",
                self.outbound_id.to_string(),
            )])),
        ))
    }
}

fn tmp_db() -> (TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("khive-test.db");
    let path = path.to_str().expect("utf8 path").to_string();
    (dir, path)
}

fn due_rfc3339() -> String {
    (Utc::now() - Duration::seconds(5)).to_rfc3339()
}

fn now_rfc3339_for_ordering_check() -> String {
    Utc::now().to_rfc3339()
}

async fn make_rt(db_path: &str) -> KhiveRuntime {
    make_rt_with_actor(db_path, None).await
}

async fn make_rt_with_actor(db_path: &str, actor_id: Option<&str>) -> KhiveRuntime {
    let cfg = RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(db_path)),
        default_namespace: Namespace::parse("local").unwrap(),
        embedding_model: None,
        additional_embedding_models: vec![],
        actor_id: actor_id.map(str::to_string),
        // Pin the pack list explicitly rather than inheriting `KHIVE_PACKS`
        // from the ambient environment: these tests drive schedule.remind
        // / schedule.cancel through the drain path and assert delivery
        // lands in the creator's comm inbox.
        packs: vec!["kg".to_string(), "schedule".to_string(), "comm".to_string()],
        ..Default::default()
    };
    KhiveRuntime::new(cfg).expect("runtime")
}

async fn drain_for_test(db_path: &str) -> Result<DrainSummary> {
    let rt = make_rt(db_path).await;
    let server = test_registry(rt.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
    run_pending_events_on(&rt, &server, false).await
}

async fn create_scheduled_event(
    rt: &KhiveRuntime,
    namespace: &str,
    trigger_at: &str,
    action_dsl: Option<&str>,
    repeat: Option<&str>,
    event_type: &str,
) -> uuid::Uuid {
    let ns = Namespace::parse(namespace).expect("ns");
    let token = rt.authorize(ns).expect("authorize");
    let props = json!({
        "trigger_at": trigger_at,
        "repeat": repeat,
        "status": "pending",
        "event_type": event_type,
        "created_by_actor": token.actor().id.clone(),
        "payload": action_dsl,
        "fired_at": null,
        "cancelled_at": null,
    });

    let content = action_dsl.unwrap_or("test reminder");
    let note = rt
        .create_note(
            &token,
            "scheduled_event",
            None,
            content,
            None,
            Some(props),
            vec![],
        )
        .await
        .expect("create_note");

    // Production schedule verbs append this immutable actor binding
    // before activating a row. Most drain tests create fixtures directly
    // through the runtime to target claim/finalize behavior, so mirror
    // that provenance explicitly. Tests for legacy/forged rows construct
    // their own notes and intentionally omit it.
    let provenance = khive_storage::Event::new(
        namespace,
        crate::CREATOR_PROVENANCE_VERB,
        EventKind::Audit,
        SubstrateKind::Note,
        format!("{}:{}", token.actor().kind, token.actor().id),
    )
    .with_target(note.id)
    .with_payload(json!({
        "provenance": crate::CREATOR_PROVENANCE_MARKER_V1,
        "event_type": event_type,
    }));
    rt.events(&token)
        .expect("events")
        .append_event(provenance)
        .await
        .expect("append creator provenance");

    note.id
}

async fn get_note_props(rt: &KhiveRuntime, id: uuid::Uuid) -> Value {
    let ns = Namespace::parse("local").unwrap();
    let token = rt.authorize(ns).expect("authorize");
    let store = rt.notes(&token).expect("notes");
    let note = store
        .get_note(id)
        .await
        .expect("get_note")
        .expect("note exists");
    note.properties.unwrap_or(json!({}))
}

async fn set_repeat_anchor_for_test(rt: &KhiveRuntime, id: uuid::Uuid, anchor: Value) {
    let mut properties = get_note_props(rt, id).await;
    properties["repeat_anchor"] = anchor;
    let token = rt.authorize(Namespace::local()).expect("authorize");
    assert!(rt
        .notes(&token)
        .expect("notes")
        .update_note_properties(id, Some(properties), Utc::now().timestamp_micros())
        .await
        .expect("set repeat anchor"));
}

async fn get_raw_note_properties(rt: &KhiveRuntime, id: uuid::Uuid) -> String {
    let mut reader = rt.sql().reader().await.expect("open SQL reader");
    let rows = reader
        .query_all(SqlStatement {
            sql: "SELECT properties FROM notes WHERE id = ?1".to_string(),
            params: vec![SqlValue::Text(id.to_string())],
            label: Some("test_get_raw_note_properties".into()),
        })
        .await
        .expect("query raw note properties");
    match rows.as_slice() {
        [row] => match row.get("properties") {
            Some(SqlValue::Text(value)) => value.clone(),
            other => panic!("unexpected properties column: {other:?}"),
        },
        other => panic!("expected one note row, got {other:?}"),
    }
}

async fn inbound_reminder_messages(rt: &KhiveRuntime, actor: &str) -> Vec<(String, Value)> {
    let mut reader = rt.sql().reader().await.expect("open SQL reader");
    let rows = reader
        .query_all(SqlStatement {
            sql: "SELECT content, properties FROM notes \
                      WHERE kind = 'message' \
                        AND json_extract(properties, '$.direction') = 'inbound' \
                        AND json_extract(properties, '$.to_actor') = ?1 \
                      ORDER BY created_at ASC, id ASC"
                .to_string(),
            params: vec![SqlValue::Text(actor.to_string())],
            label: Some("test_inbound_reminder_messages".into()),
        })
        .await
        .expect("query reminder messages");
    rows.into_iter()
        .map(|row| {
            let content = match row.get("content") {
                Some(SqlValue::Text(value)) => value.clone(),
                other => panic!("unexpected content column: {other:?}"),
            };
            let properties = match row.get("properties") {
                Some(SqlValue::Text(value)) => {
                    serde_json::from_str(value).expect("message properties JSON")
                }
                other => panic!("unexpected properties column: {other:?}"),
            };
            (content, properties)
        })
        .collect()
}

async fn note_content_count_in_namespace(
    rt: &KhiveRuntime,
    namespace: &str,
    kind: &str,
    content: &str,
) -> usize {
    let token = rt
        .authorize(Namespace::parse(namespace).expect("namespace"))
        .expect("authorize");
    rt.notes(&token)
        .expect("notes")
        .query_notes(
            namespace,
            Some(kind),
            PageRequest {
                limit: 200,
                offset: 0,
            },
        )
        .await
        .expect("query notes")
        .items
        .into_iter()
        .filter(|note| note.content == content)
        .count()
}

async fn note_content_count(rt: &KhiveRuntime, kind: &str, content: &str) -> usize {
    note_content_count_in_namespace(rt, "local", kind, content).await
}

async fn make_repeat_due_again(rt: &KhiveRuntime, id: uuid::Uuid) {
    let mut writer = rt.sql().writer().await.expect("open SQL writer");
    let rows = writer
        .execute(SqlStatement {
            sql: "UPDATE notes \
                      SET properties = json_set(properties, '$.trigger_at', ?1) \
                      WHERE id = ?2"
                .to_string(),
            params: vec![
                SqlValue::Text(due_rfc3339()),
                SqlValue::Text(id.to_string()),
            ],
            label: Some("test_repeat_due_again".into()),
        })
        .await
        .expect("make repeat due again");
    assert_eq!(rows, 1, "repeat fixture row updated");
}

async fn claim_for_test(rt: &KhiveRuntime, id: uuid::Uuid, trigger_at: &str) -> DispatchClaim {
    let parsed = trigger_at
        .parse::<DateTime<Utc>>()
        .expect("trigger timestamp");
    claim_pending_event(
        rt,
        "local",
        id,
        dispatch_occurrence_id(id, parsed),
        trigger_at,
        "anonymous:local",
        DispatchLeaseConfig::from_env(),
    )
    .await
    .expect("claim query")
    .expect("claim must succeed on a fresh pending row")
}

fn short_test_lease() -> DispatchLeaseConfig {
    DispatchLeaseConfig {
        ttl: std::time::Duration::from_millis(300),
        renew_every: std::time::Duration::from_millis(30),
    }
}

async fn expire_dispatch_lease_for_test(rt: &KhiveRuntime, id: uuid::Uuid) {
    let mut writer = rt.sql().writer().await.expect("writer");
    let rows = writer
        .execute(SqlStatement {
            sql: "UPDATE notes SET properties = json_set( \
                        properties, '$.lease_expires_at', ?1) WHERE id = ?2"
                .to_string(),
            params: vec![
                SqlValue::Integer(Utc::now().timestamp_micros() - 1),
                SqlValue::Text(id.to_string()),
            ],
            label: Some("test_expire_dispatch_lease".into()),
        })
        .await
        .expect("expire dispatch lease");
    assert_eq!(rows, 1);
}

async fn overwrite_dispatch_receipt_and_expire_for_test(
    rt: &KhiveRuntime,
    id: uuid::Uuid,
    receipt: &Value,
) {
    let mut writer = rt.sql().writer().await.expect("writer");
    let rows = writer
        .execute(SqlStatement {
            sql: "UPDATE notes SET properties = json_set( \
                        properties, '$.dispatch_receipt', json(?1), \
                        '$.lease_expires_at', ?2) WHERE id = ?3"
                .to_string(),
            params: vec![
                SqlValue::Text(serde_json::to_string(receipt).expect("serialize test receipt")),
                SqlValue::Integer(Utc::now().timestamp_micros() - 1),
                SqlValue::Text(id.to_string()),
            ],
            label: Some("test_overwrite_and_expire_dispatch_receipt".into()),
        })
        .await
        .expect("overwrite and expire dispatch receipt");
    assert_eq!(rows, 1);
}

async fn create_marker_directly(rt: &KhiveRuntime, content: &str) {
    let token = rt.authorize(Namespace::local()).expect("authorize marker");
    rt.create_note(&token, "observation", None, content, None, None, vec![])
        .await
        .expect("create simulated side effect");
}

async fn assert_unprovenanced_reminder_refused(
    daemon_actor: Option<&str>,
    repeat: Option<&str>,
    trigger_at: &str,
) {
    let (_tmp, db_path) = tmp_db();
    let forged_victim = "lambda:forged-victim";
    let rt = make_rt_with_actor(&db_path, daemon_actor).await;
    let server = test_registry(rt.clone()).expect("server");
    let token = rt
        .authorize(Namespace::local())
        .expect("authorize reminder fixture");
    let note = rt
        .create_note(
            &token,
            "scheduled_event",
            None,
            "unprovenanced reminder",
            None,
            Some(json!({
                "trigger_at": trigger_at,
                "repeat": repeat,
                "status": "pending",
                "event_type": "remind",
                "created_by_actor": forged_victim,
                "payload": null,
                "fired_at": null,
                "cancelled_at": null,
            })),
            vec![],
        )
        .await
        .expect("create hand-written reminder");
    let action_id = create_scheduled_event(
        &rt,
        "local",
        &due_rfc3339(),
        Some("stats()"),
        None,
        "schedule",
    )
    .await;

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain continues after refusing the reminder");
    assert_eq!(summary.scanned, 2);
    assert_eq!(summary.fired, 1);
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.invoked, 1);
    assert_eq!(summary.advanced, 0);
    assert_eq!(summary.retry_pending, 0);
    assert!(summary.missed.is_empty());
    assert_eq!(get_note_props(&rt, action_id).await["status"], "fired");
    for recipient in [forged_victim, daemon_actor.unwrap_or("local"), "local"] {
        assert!(inbound_reminder_messages(&rt, recipient).await.is_empty());
    }

    let response = server
        .dispatch_fixture_op(format!("get(id=\"{}\")", note.id))
        .await
        .expect("inspect refused reminder through get");
    let response: Value = serde_json::from_str(&response).expect("get response JSON");
    assert_eq!(response["results"][0]["ok"], true, "{response}");
    let props = &response["results"][0]["result"]["properties"];
    assert_eq!(props["status"], "failed", "{response}");
    assert_eq!(props["trigger_at"], trigger_at);
    assert_eq!(props["repeat"], json!(repeat));
    assert!(props["fired_at"].is_null());
    assert!(props["delivery_failed_at"].as_str().is_some());
    let error = props["delivery_error"].as_str().expect("visible refusal");
    assert!(error.contains("missing immutable creator provenance"));
    assert!(error.contains("no recipient selected"));
    assert!(error.contains("schedule.remind"));
    let receipt = &props["dispatch_receipt"];
    assert_eq!(receipt["state"], "not_invoked");
    assert_eq!(receipt["actor"], "anonymous:local");
    assert_eq!(receipt["error"], error);
    assert!(receipt["completed_at"].as_i64().is_some());

    let events = rt
        .events(&token)
        .expect("event store")
        .query_events(
            EventFilter {
                verbs: vec!["schedule.remind.fire".to_string()],
                ..Default::default()
            },
            PageRequest {
                limit: 10,
                offset: 0,
            },
        )
        .await
        .expect("query delivery failure events");
    assert!(events.items.is_empty(), "no delivery was attempted");
    let before = get_raw_note_properties(&rt, note.id).await;
    let second = run_pending_events_on(&rt, &server, false)
        .await
        .expect("second drain");
    assert_eq!(second.scanned, 0);
    assert_eq!(second.invoked, 0);
    assert_eq!(get_raw_note_properties(&rt, note.id).await, before);
}

async fn assert_reminder_delivery_failure_attribution(creator_actor: Option<&str>) {
    let (_tmp, db_path) = tmp_db();
    let namespace = "reminder-failure-tenant";
    let daemon_actor = "lambda:failure-daemon";
    let creator_rt = make_rt_with_actor(&db_path, creator_actor).await;
    let id =
        create_scheduled_event(&creator_rt, namespace, &due_rfc3339(), None, None, "remind").await;
    let expected_actor = creator_actor
        .map(|actor| format!("actor:{actor}"))
        .unwrap_or_else(|| "anonymous:local".to_string());
    let recipient = creator_actor.unwrap_or("local");
    let cfg = RuntimeConfig {
        db_path: Some(std::path::PathBuf::from(&db_path)),
        default_namespace: Namespace::parse("local").unwrap(),
        embedding_model: None,
        additional_embedding_models: vec![],
        gate: std::sync::Arc::new(DenyCommSendGate),
        actor_id: Some(daemon_actor.to_string()),
        ..Default::default()
    };
    let rt = KhiveRuntime::new(cfg).expect("runtime");
    let packs = vec!["kg".to_string(), "comm".to_string(), "schedule".to_string()];
    let server = test_registry_with_packs(rt.clone(), &packs)
        .expect("server with required reminder delivery pack");
    let action_id = create_scheduled_event(
        &rt,
        namespace,
        &due_rfc3339(),
        Some("stats()"),
        None,
        "schedule",
    )
    .await;
    let mut writer = rt.sql().writer().await.expect("open SQL writer");
    let reordered = writer
        .execute(SqlStatement {
            sql: "UPDATE notes SET created_at = CASE id WHEN ?1 THEN 1 WHEN ?2 THEN 2 END \
                      WHERE id IN (?1, ?2)"
                .to_string(),
            params: vec![
                SqlValue::Text(id.to_string()),
                SqlValue::Text(action_id.to_string()),
            ],
            label: Some("test_reminder_failure_precedes_valid_action".into()),
        })
        .await
        .expect("order reminder before action");
    assert_eq!(reordered, 2);
    drop(writer);

    let summary = run_pending_events_on(&rt, &server, false)
        .await
        .expect("drain continues after failure");

    assert_eq!(summary.scanned, 2);
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.fired, 1);
    assert_eq!(summary.retry_pending, 1);
    assert!(inbound_reminder_messages(&rt, recipient).await.is_empty());
    assert!(inbound_reminder_messages(&rt, daemon_actor)
        .await
        .is_empty());
    let props = get_note_props(&rt, id).await;
    assert_eq!(
        props["status"], "pending",
        "failed one-shot must remain retryable"
    );
    assert!(
        props["delivery_error"]
            .as_str()
            .is_some_and(|error| error.contains("denied by delivery-failure test")),
        "delivery error must be visible on the reminder row: {props:?}"
    );
    assert!(props["delivery_failed_at"].as_str().is_some());
    assert_eq!(props["dispatch_receipt"]["actor"], expected_actor);
    assert_eq!(props["dispatch_receipt"]["state"], "failed");
    let action_props = get_note_props(&rt, action_id).await;
    assert_eq!(action_props["status"], "fired");
    assert!(action_props["fired_at"].as_str().is_some());

    let token = rt
        .authorize(Namespace::parse(namespace).expect("namespace"))
        .expect("authorize");
    let events = rt
        .events(&token)
        .expect("event store")
        .query_events(
            EventFilter {
                verbs: vec!["schedule.remind.fire".to_string()],
                ..Default::default()
            },
            PageRequest {
                limit: 10,
                offset: 0,
            },
        )
        .await
        .expect("query reminder failure events");
    assert_eq!(events.items.len(), 1, "one reminder delivery failure event");
    let event = &events.items[0];
    assert_eq!(event.outcome, EventOutcome::Error);
    assert_eq!(event.target_id, Some(id));
    assert_eq!(event.actor, expected_actor);
    assert_eq!(event.namespace, namespace);
    assert_eq!(event.payload["recipient_actor"], recipient);
    assert_eq!(event.payload["scheduled_event_id"], id.to_string());
    assert!(event.payload["error"]
        .as_str()
        .is_some_and(|error| error.contains("denied by delivery-failure test")));
}

async fn force_set_properties(rt: &KhiveRuntime, id: uuid::Uuid, properties: &Value) {
    let props_json = serde_json::to_string(properties).expect("serialize");
    let mut writer = rt.sql().writer().await.expect("writer");
    let rows = writer
        .execute(SqlStatement {
            sql: "UPDATE notes SET properties = ?1 WHERE id = ?2".to_string(),
            params: vec![SqlValue::Text(props_json), SqlValue::Text(id.to_string())],
            label: Some("test_force_set_properties".into()),
        })
        .await
        .expect("force update");
    assert_eq!(rows, 1, "test setup: row must exist");
}

fn assert_reserved_property_refusal(error: &anyhow::Error) {
    match error.downcast_ref::<khive_runtime::RuntimeError>() {
        Some(khive_runtime::RuntimeError::InvalidInput(message)) => {
            assert!(message.contains("khive:secret_gate"), "{message}");
        }
        other => panic!("expected typed reserved-property refusal, got {other:?}: {error}"),
    }
}

async fn plant_reserved_property(rt: &KhiveRuntime, id: uuid::Uuid) -> (Value, String) {
    let mut properties = get_note_props(rt, id).await;
    properties["khive:secret_gate"] = json!("caller-forged");
    force_set_properties(rt, id, &properties).await;
    let raw = get_raw_note_properties(rt, id).await;
    (properties, raw)
}

// Unit tests for next_trigger_at

// ── ADR-106 missed-event policy ─────────────────────────────────────────

// `run_pending_events`'s wrapper seam must not misread a default
// namespace as an explicit actor override. These tests exercise the real
// config-discovery path (process cwd / `HOME`); the helpers below mirror
// `serve_tests.rs`'s own equivalents, kept local since they are test-only.

struct SeatEnv {
    original_cwd: std::path::PathBuf,
    original_home: Option<std::ffi::OsString>,
    _isolated_home: tempfile::TempDir,
}

impl SeatEnv {
    fn enter(project_root: &std::path::Path) -> Self {
        let original_cwd = std::env::current_dir().expect("read cwd");
        let original_home = std::env::var_os("HOME");
        let isolated_home = tempfile::tempdir().expect("isolated HOME tempdir");
        std::env::set_current_dir(project_root).expect("chdir into seat project root");
        std::env::set_var("HOME", isolated_home.path());
        Self {
            original_cwd,
            original_home,
            _isolated_home: isolated_home,
        }
    }
}

impl Drop for SeatEnv {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.original_cwd);
        match &self.original_home {
            Some(h) => std::env::set_var("HOME", h),
            None => std::env::remove_var("HOME"),
        }
    }
}

// ── scheduled-error-scan: falsifiability arms ───────────────────────────
//
// A handler failure whose message matches a real credential pattern must
// never reach a stored `scheduled_event` record, the emitted delivery-
// failure log, or the durable `schedule.remind.fire` audit event in raw
// form -- but on the drain's two direct-SQL receipt writes (this is the
// DRAIN path: the dispatch already happened and the lease is already
// held), the real outcome must still land durably, masked rather than
// refused, so the row leaves `"firing"` instead of sitting there for
// expired-lease recovery to reclassify it as `"indeterminate"`.
// `AKIAIOSFODNN7EXAMPLE` is AWS's own published example access-key // gitleaks:allow
// id (docs.aws.amazon.com), obviously synthetic and recognized by the
// `aws-access-key-id` detector regardless of surrounding prose.

#[derive(Debug)]
struct DenyCommSendWithCredentialGate;

impl Gate for DenyCommSendWithCredentialGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb == "comm.send" {
            Ok(GateDecision::deny(
                "comm.send denied: credential AKIAIOSFODNN7EXAMPLE in body", // gitleaks:allow
            ))
        } else {
            Ok(GateDecision::allow())
        }
    }
}

#[derive(Clone, Default)]
struct CapturedDrainLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CapturedDrainLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("captured drain log mutex poisoned")
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedDrainLog {
    type Writer = CapturedDrainLog;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl CapturedDrainLog {
    fn contents(&self) -> String {
        String::from_utf8(
            self.0
                .lock()
                .expect("captured drain log mutex poisoned")
                .clone(),
        )
        .expect("captured drain logs are UTF-8")
    }
}

// Test-only replacement for server construction. All operations use the actual
// registry, registered packs, configured gate/actor, and trusted audit sink.
pub(super) fn test_registry(rt: KhiveRuntime) -> Result<khive_runtime::VerbRegistry> {
    let packs = rt.config().packs.clone();
    test_registry_with_packs(rt, &packs)
}

fn test_registry_with_packs(
    rt: KhiveRuntime,
    packs: &[String],
) -> Result<khive_runtime::VerbRegistry> {
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.with_default_namespace(rt.config().default_namespace.as_str());
    builder.with_actor_id(rt.config().actor_id.clone());
    builder.with_visible_namespaces(rt.config().visible_namespaces.clone());
    builder.with_owned_namespaces(rt.config().owned_namespaces.clone());
    builder.with_gate(rt.config().gate.clone());
    builder.with_runtime_event_store(&rt)?;
    for pack in packs {
        match pack.as_str() {
            "kg" => {
                builder.register(khive_pack_kg::KgPack::new(rt.clone()));
            }
            "schedule" => {
                builder.register(crate::SchedulePack::new(rt.clone()));
            }
            "comm" => {
                builder.register(khive_pack_comm::CommPack::new(rt.clone()));
            }
            // Existing explicit drain fixtures exercise only these three packs.
            _ => {}
        }
    }
    Ok(builder.build()?)
}

#[async_trait::async_trait]
trait FixtureDispatch {
    async fn dispatch_fixture_op(&self, ops: String) -> Result<String>;
}

#[async_trait::async_trait]
impl FixtureDispatch for khive_runtime::VerbRegistry {
    async fn dispatch_fixture_op(&self, ops: String) -> Result<String> {
        let parsed = khive_request::parse_request(&ops)?;
        assert_eq!(parsed.ops.len(), 1, "existing fixture must name one op");
        let op = &parsed.ops[0];
        let args = op
            .args
            .iter()
            .map(|(key, value)| {
                let khive_request::ArgValue::Value(value) = value else {
                    panic!("fixture literal")
                };
                (key.clone(), value.clone())
            })
            .collect::<serde_json::Map<_, _>>();
        let entry = match self
            .dispatch_with_disposition(&op.tool, Value::Object(args), None)
            .await
        {
            Ok(result) => json!({"ok": true, "tool": op.tool, "result": result}),
            Err(error) => {
                let (error, boundary) = error.into_parts();
                khive_runtime::failure_entry_parts(khive_runtime::FailureEntrySource::Runtime {
                    error,
                    boundary,
                })
                .into_entry(&op.tool)
            }
        };
        Ok(serde_json::to_string(&json!({"results": [entry]}))?)
    }
}

#[path = "legacy_01_tests.rs"]
mod legacy_01_tests;

#[path = "legacy_02_tests.rs"]
mod legacy_02_tests;

#[path = "legacy_03_tests.rs"]
mod legacy_03_tests;
