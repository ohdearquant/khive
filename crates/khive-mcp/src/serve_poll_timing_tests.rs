use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Boundary {
    #[cfg(feature = "channel-email")]
    EmailBeforePoll,
    #[cfg(feature = "channel-email")]
    EmailBeforeCommit,
    #[cfg(feature = "test-channel-timing")]
    TelegramBeforePoll,
    #[cfg(feature = "test-channel-timing")]
    TelegramBeforeCommit,
}

struct Gate {
    boundary: Boundary,
    entered: Notify,
    release: Semaphore,
    arrivals: AtomicUsize,
}

impl Gate {
    fn new(boundary: Boundary) -> Arc<Self> {
        Arc::new(Self {
            boundary,
            entered: Notify::new(),
            release: Semaphore::new(0),
            arrivals: AtomicUsize::new(0),
        })
    }
}

tokio::task_local! {
    static ACTIVE: Arc<Gate>;
}

pub(super) async fn at(boundary: Boundary) {
    let Ok(gate) = ACTIVE.try_with(Arc::clone) else {
        return;
    };
    if gate.boundary == boundary {
        gate.arrivals.fetch_add(1, Ordering::SeqCst);
        gate.entered.notify_one();
        gate.release
            .acquire()
            .await
            .expect("fixture release remains open")
            .forget();
    }
}

async fn reach(gate: &Gate, task: &mut tokio::task::JoinHandle<()>) {
    if tokio::time::timeout(Duration::from_secs(20), gate.entered.notified())
        .await
        .is_err()
    {
        task.abort();
        let _ = task.await;
        panic!("actual coordinator did not reach the declared timing boundary");
    }
}

async fn finish(mut task: tokio::task::JoinHandle<()>) {
    match tokio::time::timeout(Duration::from_secs(10), &mut task).await {
        Ok(result) => result.expect("coordinator must not panic"),
        Err(_) => {
            task.abort();
            let _ = task.await;
            panic!("released coordinator did not finish; not an intended semantic failure");
        }
    }
}

fn registry() -> khive_runtime::VerbRegistry {
    registry_with_gate(None)
}

fn registry_with_gate(gate: Option<khive_runtime::GateRef>) -> khive_runtime::VerbRegistry {
    let runtime = khive_runtime::KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    if let Some(gate) = gate {
        builder.with_gate(gate);
    }
    khive_runtime::PackRegistry::register_packs(
        &["kg".to_string(), "comm".to_string()],
        runtime,
        &mut builder,
    )
    .expect("real kg and comm packs");
    builder.build().expect("real registry")
}

/// Stored inbound rows belong to the poll loop's landing actor, so they are
/// listed through that mailbox owner. `None` reads as the anonymous caller.
async fn messages(
    registry: &khive_runtime::VerbRegistry,
    actor_id: Option<&str>,
) -> Result<serde_json::Value, khive_runtime::RuntimeError> {
    registry
        .dispatch_with_identity(
            "list",
            serde_json::json!({
                "namespace": "local", "kind": "message", "limit": 50,
            }),
            Some(khive_runtime::RequestIdentity {
                namespace: "local".to_string(),
                actor_id: actor_id.map(str::to_string),
                ..Default::default()
            }),
        )
        .await
        .map(|value| value["items"].clone())
}

async fn observe<T>(
    future: impl std::future::Future<Output = T>,
    task: &mut tokio::task::JoinHandle<()>,
) -> T {
    match tokio::time::timeout(Duration::from_secs(20), future).await {
        Ok(value) => value,
        Err(_) => {
            task.abort();
            let _ = task.await;
            panic!("parked-state observation timed out; not an intended semantic failure");
        }
    }
}

#[cfg(feature = "channel-email")]
mod email {
    use super::*;
    use async_trait::async_trait;
    use chrono::{DateTime, Utc};
    use khive_channel::{
        Channel, ChannelCheckpoint, ChannelEnvelope, ChannelError, ChannelPollAttempt,
        ChannelPollPage, StoredChannelCheckpoint,
    };

    const KIND: &str = "mock_timing";
    const SOURCE: &str = "timing-fixture";

    struct ReadyPage {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl Channel for ReadyPage {
        fn kind(&self) -> &'static str {
            KIND
        }
        async fn send(&self, _: ChannelEnvelope) -> Result<(), ChannelError> {
            panic!("inbound fixture must not send");
        }
        async fn poll(&self, _: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            panic!("email coordinator must use poll_page");
        }
        async fn poll_page(
            &self,
            _: DateTime<Utc>,
            _: Option<&StoredChannelCheckpoint>,
        ) -> Result<ChannelPollPage, ChannelError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ChannelPollPage {
                envelopes: vec![ChannelEnvelope::new(
                    "mock_timing:sender",
                    "mock_timing:receiver",
                    "timing selected page",
                )
                .with_external_id("timing-page:9")],
                next_checkpoint: Some(checkpoint(9)),
            })
        }
    }

    fn checkpoint(high_water: u64) -> ChannelCheckpoint {
        ChannelCheckpoint {
            source: SOURCE.into(),
            generation: 1,
            high_water: Some(high_water),
        }
    }

    async fn run(boundary: Boundary, expect_commit: bool) {
        let registry = registry();
        commit_channel_cursor(&registry, KIND, KIND, &checkpoint(7))
            .await
            .expect("seed actual checkpoint");
        let initial = load_channel_cursor(&registry, KIND, KIND)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(initial.checkpoint, checkpoint(7));
        assert_eq!(
            messages(&registry, Some("actor:test")).await.unwrap(),
            serde_json::json!([])
        );
        let channel = Arc::new(ReadyPage {
            calls: AtomicUsize::new(0),
        });
        let mut channels = khive_channel::ChannelRegistry::new();
        channels.register(channel.clone());
        let token = CancellationToken::new();
        let gate = Gate::new(boundary);
        let selected_keys = crate::serve::channel_registration::test_channel_keys(&channels);
        let mut task = tokio::spawn(ACTIVE.scope(
            gate.clone(),
            channel_poll_loop_registered(
                Arc::new(channels),
                selected_keys,
                registry.clone(),
                "local".into(),
                "actor:test".into(),
                token.clone(),
            ),
        ));
        reach(&gate, &mut task).await;
        // Observe while the exact loop-owned boundary is parked; assertions follow cleanup.
        let (parked_checkpoint, parked_messages) = observe(
            async {
                (
                    load_channel_cursor(&registry, KIND, KIND).await,
                    messages(&registry, Some("actor:test")).await,
                )
            },
            &mut task,
        )
        .await;
        let parked_calls = channel.calls.load(Ordering::SeqCst);
        let cancelled_before = token.is_cancelled();
        token.cancel();
        gate.release.add_permits(1);
        finish(task).await;
        assert!(
            !cancelled_before,
            "cancellation must follow the actual boundary arrival"
        );
        assert_eq!(gate.arrivals.load(Ordering::SeqCst), 1);
        assert_eq!(parked_checkpoint.unwrap().unwrap(), initial);
        let parked_messages = parked_messages.unwrap();
        assert_eq!(parked_calls, usize::from(expect_commit));
        assert_eq!(
            parked_messages.as_array().unwrap().len(),
            usize::from(expect_commit)
        );
        if expect_commit {
            assert_eq!(
                parked_messages[0]["properties"]["external_id"],
                "timing-page:9"
            );
        }
        let final_checkpoint = load_channel_cursor(&registry, KIND, KIND)
            .await
            .unwrap()
            .unwrap();
        let final_messages = messages(&registry, Some("actor:test")).await.unwrap();
        eprintln!("email timing controls passed: {boundary:?}; existing checkpoint and real ingest observed");
        assert_eq!(
            final_checkpoint.checkpoint,
            checkpoint(if expect_commit { 9 } else { 7 }),
            "email timing checkpoint boundary"
        );
        assert_eq!(
            final_messages.as_array().unwrap().len(),
            usize::from(expect_commit),
            "email timing persisted rows"
        );
        assert_eq!(
            channel.calls.load(Ordering::SeqCst),
            usize::from(expect_commit),
            "cancel-first must not poll the ready page"
        );
        if expect_commit {
            assert_eq!(
                final_messages, parked_messages,
                "completed ingest survives cancellation without duplication"
            );
        } else {
            assert_eq!(
                final_checkpoint, initial,
                "cancel-first preserves the full stored checkpoint including commit time"
            );
        }
    }

    const BODY_TIMEOUT: &str = "IMAP UID FETCH body timed out (16s) for UID 9 (UIDVALIDITY 1)";
    const EMAIL_KIND: &str = "email";
    const OVERSIZED_ID: &str = "imap:mail.example:reader@example.com:1:8";

    #[derive(Default)]
    struct InterruptedPage {
        attempts: std::sync::Mutex<Vec<(DateTime<Utc>, Option<ChannelCheckpoint>)>>,
        replay_first_page: bool,
    }

    #[async_trait]
    impl Channel for InterruptedPage {
        fn kind(&self) -> &'static str {
            EMAIL_KIND
        }

        fn quarantine_retention_limit(&self) -> Option<usize> {
            Some(0)
        }

        async fn send(&self, _: ChannelEnvelope) -> Result<(), ChannelError> {
            panic!("inbound fixture must not send");
        }

        async fn poll(&self, _: DateTime<Utc>) -> Result<Vec<ChannelEnvelope>, ChannelError> {
            panic!("email coordinator must use the checkpointed poll");
        }

        async fn poll_page(
            &self,
            since: DateTime<Utc>,
            checkpoint: Option<&StoredChannelCheckpoint>,
        ) -> Result<ChannelPollPage, ChannelError> {
            let attempt = self.poll_page_with_interruption(since, checkpoint).await?;
            match attempt.interruption {
                Some(error) => Err(error),
                None => Ok(attempt.page),
            }
        }

        async fn poll_page_with_interruption(
            &self,
            since: DateTime<Utc>,
            checkpoint_in: Option<&StoredChannelCheckpoint>,
        ) -> Result<ChannelPollAttempt, ChannelError> {
            let mut attempts = self.attempts.lock().unwrap();
            attempts.push((since, checkpoint_in.map(|stored| stored.checkpoint.clone())));
            let timeout = || ChannelError::Transport(BODY_TIMEOUT.into());
            let (uids, interruption) = match attempts.len() {
                1 => ([7, 8], Some(timeout())),
                2 if self.replay_first_page => ([7, 8], Some(timeout())),
                2 => return Err(timeout()),
                3 => ([9, 10], None),
                _ => panic!("unexpected poll after the retry succeeded"),
            };
            Ok(ChannelPollAttempt {
                page: ChannelPollPage {
                    envelopes: uids
                        .into_iter()
                        .map(|uid| {
                            if uid == 8 {
                                let mut envelope = ChannelEnvelope::new(
                                    "email:quarantine",
                                    "email:sender@example.com",
                                    "(khive: IMAP message UID 8 was quarantined: too-large)",
                                )
                                .with_quarantine_replay(Vec::new(), "email:sender@example.com")
                                .with_external_id(OVERSIZED_ID)
                                .with_legacy_external_id("imap:mail.example:1:8");
                                envelope
                                    .metadata
                                    .insert("quarantined".into(), "true".into());
                                envelope
                                    .metadata
                                    .insert("quarantine_reason".into(), "too-large".into());
                                return envelope;
                            }
                            ChannelEnvelope::new(
                                "email:sender@example.com",
                                "email:reader@example.com",
                                "timing selected page",
                            )
                            .with_external_id(format!("timing-page:{uid}"))
                        })
                        .collect(),
                    next_checkpoint: Some(checkpoint(uids[1])),
                },
                interruption,
            })
        }
    }

    fn assert_oversized_disposition(rows: &serde_json::Value) {
        let oversized = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["properties"]["external_id"] == OVERSIZED_ID)
            .expect("UID 8's terminal quarantine is durably stored");
        assert_eq!(oversized["properties"]["quarantined"], "true");
        assert_eq!(oversized["properties"]["quarantine_reason"], "too-large");
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn body_timeout_commits_settled_prefix_and_retry_delivers_each_uid_once() {
        let registry = registry();
        let channel = Arc::new(InterruptedPage::default());
        let mut channels = khive_channel::ChannelRegistry::new();
        channels.register(channel.clone());
        let token = CancellationToken::new();
        let gate = Gate::new(Boundary::EmailBeforePoll);
        let selected_keys = crate::serve::channel_registration::test_channel_keys(&channels);
        let mut task = tokio::spawn(ACTIVE.scope(
            gate.clone(),
            channel_poll_loop_registered(
                Arc::new(channels),
                selected_keys,
                registry.clone(),
                "local".into(),
                "actor:test".into(),
                token.clone(),
            ),
        ));

        let snapshot = || async {
            (
                load_channel_cursor(&registry, EMAIL_KIND, EMAIL_KIND)
                    .await
                    .unwrap(),
                messages(&registry, Some("actor:test")).await.unwrap(),
                registry
                    .dispatch("comm.health", serde_json::json!({}))
                    .await
                    .unwrap(),
            )
        };
        reach(&gate, &mut task).await;
        gate.release.add_permits(1);
        reach(&gate, &mut task).await;
        let (prefix_checkpoint, prefix_rows, prefix_health) = observe(snapshot(), &mut task).await;
        gate.release.add_permits(1);
        reach(&gate, &mut task).await;
        let (blocked_checkpoint, blocked_rows, blocked_health) =
            observe(snapshot(), &mut task).await;
        gate.release.add_permits(1);
        reach(&gate, &mut task).await;
        token.cancel();
        gate.release.add_permits(1);
        finish(task).await;
        let (recovered_checkpoint, recovered_rows, recovered_health) = snapshot().await;

        let prefix_checkpoint = prefix_checkpoint.expect("settled prefix was committed");
        assert_eq!(prefix_checkpoint.checkpoint, checkpoint(8));
        assert_eq!(blocked_checkpoint, Some(prefix_checkpoint));
        assert_eq!(recovered_checkpoint.unwrap().checkpoint, checkpoint(10));

        let stored_ids = |rows: &serde_json::Value| {
            let mut ids: Vec<_> = rows
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    row["properties"]["external_id"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
                .collect();
            ids.sort_unstable();
            ids
        };
        assert_eq!(stored_ids(&prefix_rows), [OVERSIZED_ID, "timing-page:7"]);
        assert_oversized_disposition(&prefix_rows);
        assert_eq!(blocked_rows, prefix_rows);
        assert_eq!(
            stored_ids(&recovered_rows),
            [
                OVERSIZED_ID,
                "timing-page:10",
                "timing-page:7",
                "timing-page:9"
            ]
        );

        let attempt_records = channel.attempts.lock().unwrap();
        assert_eq!(attempt_records.len(), 3);
        assert_eq!(attempt_records[0].1, None);
        assert_eq!(attempt_records[1].1, Some(checkpoint(8)));
        assert_eq!(attempt_records[2].1, Some(checkpoint(8)));
        assert!(attempt_records
            .iter()
            .all(|(since, _)| *since == attempt_records[0].0));

        for (health, count) in [
            (prefix_health, 1),
            (blocked_health, 2),
            (recovered_health, 0),
        ] {
            let row = health["channels"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["channel_kind"] == EMAIL_KIND)
                .expect("channel writes an existing heartbeat row");
            assert_eq!(row["consecutive_failures"], count);
            assert_eq!(row["last_error"]["class"], "transport");
            assert_eq!(
                row["last_error"]["message"],
                format!("transport error: {BODY_TIMEOUT}")
            );
        }
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn interrupted_checkpoint_waits_for_uid_eight_quarantine_to_persist() {
        #[derive(Debug, Default)]
        struct UidEightGate {
            refuse: std::sync::atomic::AtomicBool,
            refusals: AtomicUsize,
        }

        impl khive_runtime::Gate for UidEightGate {
            fn check(
                &self,
                request: &khive_runtime::GateRequest,
            ) -> Result<khive_runtime::GateDecision, khive_runtime::GateError> {
                if request.verb == "comm.ingest"
                    && request.args["external_id"] == OVERSIZED_ID
                    && self.refuse.load(Ordering::SeqCst)
                {
                    self.refusals.fetch_add(1, Ordering::SeqCst);
                    return Ok(khive_runtime::GateDecision::deny("UID 8 fixture refusal"));
                }
                Ok(khive_runtime::GateDecision::allow())
            }
        }

        let ingest_gate = Arc::new(UidEightGate::default());
        ingest_gate.refuse.store(true, Ordering::SeqCst);
        let registry = registry_with_gate(Some(ingest_gate.clone()));
        commit_channel_cursor(&registry, EMAIL_KIND, EMAIL_KIND, &checkpoint(6))
            .await
            .expect("seed prior confirmed progress");
        let cursor = || load_channel_cursor(&registry, EMAIL_KIND, EMAIL_KIND);
        let before = cursor().await.unwrap().expect("seeded checkpoint");
        let channel = Arc::new(InterruptedPage {
            replay_first_page: true,
            ..InterruptedPage::default()
        });
        let mut channels = khive_channel::ChannelRegistry::new();
        channels.register(channel.clone());
        let selected_keys = crate::serve::channel_registration::test_channel_keys(&channels);
        let channels = Arc::new(channels);
        let start = |gate, token: &CancellationToken| {
            tokio::spawn(ACTIVE.scope(
                gate,
                channel_poll_loop_registered(
                    channels.clone(),
                    selected_keys.clone(),
                    registry.clone(),
                    "local".into(),
                    "actor:test".into(),
                    token.clone(),
                ),
            ))
        };
        let token = CancellationToken::new();
        let gate = Gate::new(Boundary::EmailBeforePoll);
        let mut task = start(gate.clone(), &token);
        reach(&gate, &mut task).await;
        gate.release.add_permits(1);
        reach(&gate, &mut task).await;
        token.cancel();
        gate.release.add_permits(1);
        finish(task).await;

        assert!(ingest_gate.refusals.load(Ordering::SeqCst) > 0);
        assert_eq!(cursor().await.unwrap(), Some(before.clone()));
        let rows = messages(&registry, Some("actor:test")).await.unwrap();
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 1, "only the ordinary UID committed");
        assert_eq!(rows[0]["properties"]["external_id"], "timing-page:7");

        ingest_gate.refuse.store(false, Ordering::SeqCst);
        let token = CancellationToken::new();
        let gate = Gate::new(Boundary::EmailBeforeCommit);
        let mut task = start(gate.clone(), &token);
        reach(&gate, &mut task).await;
        let rows = observe(messages(&registry, Some("actor:test")), &mut task)
            .await
            .unwrap();
        assert_oversized_disposition(&rows);
        assert_eq!(rows.as_array().unwrap().len(), 2, "UID 7 replay deduped");
        assert_eq!(cursor().await.unwrap(), Some(before));
        token.cancel();
        gate.release.add_permits(1);
        finish(task).await;
        assert_eq!(
            cursor().await.unwrap().unwrap().checkpoint,
            checkpoint(8),
            "the checkpoint advances only after UID 8 commits"
        );
        assert_eq!(
            channel.attempts.lock().unwrap()[1].1,
            Some(checkpoint(6)),
            "the retry starts from the prior settled checkpoint"
        );
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn both_ready_cancel_wins_before_transport_selection() {
        run(Boundary::EmailBeforePoll, false).await;
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn cancellation_at_selected_page_commit_finishes_checkpoint() {
        run(Boundary::EmailBeforeCommit, true).await;
    }
}

#[cfg(feature = "test-channel-timing")]
mod telegram {
    use super::*;
    use chrono::Utc;
    use khive_channel::Channel;
    use khive_channel_telegram::test_support::TelegramTimingFixture;

    async fn run(boundary: Boundary, expect_commit: bool) {
        let fixture = TelegramTimingFixture::ready();
        let channel = fixture.channel();
        assert_eq!(channel.poll(Utc::now()).await.unwrap().len(), 1);
        channel.commit_offset();
        assert_eq!(channel.poll(Utc::now()).await.unwrap().len(), 1);
        assert_eq!(
            fixture.offsets(),
            (Some(7), Some(9)),
            "prime with actual poll/commit methods"
        );
        assert_eq!(fixture.requested_offsets(), vec![None, Some(7)]);
        assert_eq!(
            fixture.remaining_pages(),
            1,
            "the third transport response is immediately ready"
        );
        let registry = registry();
        assert_eq!(
            messages(&registry, None).await.unwrap(),
            serde_json::json!([])
        );
        let token = CancellationToken::new();
        let gate = Gate::new(boundary);
        let channels = isolated_test_registry(channel.clone());
        let mut task = tokio::spawn(ACTIVE.scope(
            gate.clone(),
            telegram_poll_loop_registered(
                channel,
                channels,
                registry.clone(),
                "local".into(),
                "local".into(),
                token.clone(),
            ),
        ));
        reach(&gate, &mut task).await;
        let parked_offsets = fixture.offsets();
        let parked_requests = fixture.requested_offsets();
        let parked_pages = fixture.remaining_pages();
        let parked_messages = observe(messages(&registry, None), &mut task).await;
        let cancelled_before = token.is_cancelled();
        token.cancel();
        gate.release.add_permits(1);
        finish(task).await;
        assert!(
            !cancelled_before,
            "cancellation must follow actual coordinator arrival"
        );
        assert_eq!(gate.arrivals.load(Ordering::SeqCst), 1);
        assert_eq!(
            parked_offsets,
            (Some(7), Some(if expect_commit { 11 } else { 9 }))
        );
        assert_eq!(
            parked_requests,
            if expect_commit {
                vec![None, Some(7), Some(7)]
            } else {
                vec![None, Some(7)]
            }
        );
        assert_eq!(parked_pages, usize::from(!expect_commit));
        let parked_messages = parked_messages.unwrap();
        assert_eq!(
            parked_messages.as_array().unwrap().len(),
            usize::from(expect_commit)
        );
        if expect_commit {
            assert_eq!(parked_messages[0]["properties"]["external_id"], "tg:555:10");
        }
        let final_messages = messages(&registry, None).await.unwrap();
        eprintln!("telegram timing controls passed: {boundary:?}; actual adapter offsets and real ingest observed");
        assert_eq!(
            fixture.offsets(),
            if expect_commit {
                (Some(11), None)
            } else {
                (Some(7), Some(9))
            },
            "telegram timing offset boundary"
        );
        assert_eq!(
            fixture.requested_offsets(),
            parked_requests,
            "cancel-first must not issue the ready poll"
        );
        assert_eq!(fixture.remaining_pages(), parked_pages);
        assert_eq!(
            final_messages, parked_messages,
            "selected ingest survives cancellation; tie adds no rows"
        );
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn both_ready_cancel_wins_with_real_adapter_offsets() {
        run(Boundary::TelegramBeforePoll, false).await;
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn cancellation_at_selected_batch_commit_finishes_real_offset() {
        run(Boundary::TelegramBeforeCommit, true).await;
    }
}
