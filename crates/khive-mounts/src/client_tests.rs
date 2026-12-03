use super::*;
use khive_runtime::RuntimeError;

fn job(deadline: Instant) -> (Job, oneshot::Receiver<Result<Value, Failure>>) {
    let (reply, receiver) = oneshot::channel();
    let job = Job {
        operation: Operation::Catalog,
        reply,
        deadline,
        sent: Arc::new(AtomicBool::new(false)),
    };
    (job, receiver)
}

#[tokio::test]
async fn expired_queued_job_replies_with_timeout() {
    let (job, receiver) = job(Instant::now() - Duration::from_millis(1));

    assert!(job.into_ready().is_none());
    let failure = receiver
        .await
        .expect("the worker must reply to a queued job")
        .expect_err("the expired job must be refused");
    assert_eq!(failure.class, "tool_timeout");
    assert_eq!(failure.reason, "deadline_exceeded");
    assert!(!failure.sent, "a queued job was never sent");
}

#[test]
fn a_send_refused_by_its_fence_is_not_marked_sent() {
    let (expired, _receiver) = job(Instant::now() - Duration::from_millis(1));
    let fence = CallFence {
        reply: &expired.reply,
        deadline: expired.deadline,
        sent: &expired.sent,
    };
    let refused = fence.begin_send().expect_err("the deadline has passed");
    assert_eq!(refused.class, "tool_timeout");
    assert!(!fence.sent());

    // Control: a live fence marks the request sent.
    let (live, _receiver) = job(Instant::now() + Duration::from_secs(60));
    let fence = CallFence {
        reply: &live.reply,
        deadline: live.deadline,
        sent: &live.sent,
    };
    fence.begin_send().expect("the fence is open");
    assert!(fence.sent());
}

#[test]
fn a_refusal_on_size_names_the_frame_bound() {
    for (failure, reason) in [
        (Failure::error("request_too_large"), "request_too_large"),
        (Failure::response_too_large(), "response_too_large"),
    ] {
        let error = failure.wire("demo");
        let RuntimeError::Khive(error) = &error else {
            panic!("a mount error is a khive error: {error:?}");
        };
        let details = error.details().expect("details");
        assert_eq!(details.get("reason"), Some(reason));
        assert_eq!(details.get("limit_bytes"), Some("4194304"));
        assert_eq!(details.get("sent"), Some("false"));
    }
    assert_eq!(Failure::response_too_large().class, "tool_malformed");
    // Control: an error not about size names no bound.
    let error = Failure::timeout().wire("demo");
    let RuntimeError::Khive(error) = &error else {
        panic!("a mount error is a khive error: {error:?}");
    };
    assert_eq!(error.details().expect("details").get("limit_bytes"), None);
}
