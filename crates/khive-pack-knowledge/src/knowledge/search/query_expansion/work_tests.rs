use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch};

fn limits() -> ExpansionLimits {
    serde_json::from_value(serde_json::json!({
        "cache_bytes":0,"cache_entries":0,"cache_ttl_seconds":0,
        "child_deadline_ms":10000,"return_reserve_ms":1000,"max_inflight":1,
        "extra_fts_calls":3,"extra_fts_rows":5,"extra_embedding_calls":4,
        "extra_ann_calls":12,"extra_ann_raw_candidates":5,
        "extra_namespace_backend_calls":192,"extra_row_hydrations":1536,
        "max_fused_candidates":127,"max_generated_variants":3,
        "max_generated_bytes":1024,"max_variant_bytes":256,"max_output_tokens":192,
    }))
    .unwrap()
}

#[tokio::test]
async fn generated_phase_settles_after_stop_while_baseline_keeps_early_return() {
    for generated in [false, true] {
        let (cancel, cancelled) = watch::channel(false);
        let (entered, entry) = oneshot::channel();
        let (release, released) = oneshot::channel();
        let completed = Arc::new(AtomicBool::new(false));
        let completed_worker = completed.clone();
        let job = tokio::spawn(async move {
            khive_storage::scope_request_read_cancellation(cancelled, async move {
                let read = async move {
                    entered.send(()).unwrap();
                    released.await.unwrap();
                    completed_worker.store(true, Ordering::SeqCst);
                };
                if generated {
                    scope(
                        &limits(),
                        Instant::now() + Duration::from_secs(10),
                        CancellationToken::new(),
                        read_phase("fixture.phase", read),
                    )
                    .await
                } else {
                    read_phase("fixture.phase", read).await
                }
            })
            .await
        });
        entry.await.unwrap();
        cancel.send(true).unwrap();
        if generated {
            tokio::task::yield_now().await;
            release
                .send(())
                .expect("generated phase retains its backing future");
            assert!(job.await.unwrap().is_err());
            assert!(completed.load(Ordering::SeqCst));
        } else {
            assert!(job.await.unwrap().is_err());
            assert!(!completed.load(Ordering::SeqCst));
            assert!(
                release.send(()).is_err(),
                "baseline early-return remains unchanged"
            );
        }
    }
}

#[tokio::test]
async fn fixed_variant_quotas_do_not_recycle_unused_or_repeated_prefix_work() {
    assert_eq!(
        (0..3).map(|i| quota(5, 3, i)).collect::<Vec<_>>(),
        vec![2, 2, 1]
    );
    scope(
        &limits(),
        Instant::now() + Duration::from_secs(10),
        CancellationToken::new(),
        async {
            begin_variant(3, 3);
            assert_eq!(fts_window(2).unwrap(), 2);
            assert_eq!(ann_window(2).unwrap(), 2);
            // Start the second variant with its allocated two units, not three:
            // the first variant's unused unit is never donated.
            begin_variant(2, 2);
            assert_eq!(fts_window(1).unwrap(), 1);
            assert_eq!(ann_window(1).unwrap(), 1);
            assert_eq!(ann_window(1).unwrap(), 1); // repeated prefix is charged again
            assert!(ann_window(1).is_err());
            assert!(!active());
            begin_variant(3, 3);
            assert!(charge(ExpansionCharge::NamespaceBackendCalls, 0).is_err());
        },
    )
    .await;
    // The same hooks do not impose expansion limits on the original pipeline.
    assert_eq!(fts_window(10_000).unwrap(), 10_000);
}
