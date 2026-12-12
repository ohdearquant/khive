//! Transport allowances for the same parsed request used by dispatch.

use std::time::Duration;

use khive_request::{parse_request, ArgValue, ParsedOp, ParsedRequest};
#[cfg(unix)]
use khive_runtime::{classify_operation, OperationAccess, VerbRegistry};

/// Connect/write, scheduling and response serialization allowance beyond the
/// handler's intentional wait. This is not an unbounded slow-peer exemption.
const LONG_POLL_MARGIN: Duration = Duration::from_secs(5);

#[cfg(unix)]
pub(crate) fn read_replay_safe(ops: &str) -> bool {
    parse_request(ops).is_ok_and(|parsed| {
        !parsed.ops.is_empty()
            && parsed.ops.iter().all(|op| {
                classify_operation(&op.tool) == Some(OperationAccess::Read)
                    && !VerbRegistry::SIDE_EFFECTING_ASSERTIVE_VERBS.contains(&op.tool.as_str())
            })
    })
}

pub(crate) fn read_timeout(ops: &str, configured: Duration) -> Duration {
    parse_request(ops).map_or(configured, |parsed| {
        parsed_read_timeout(&parsed, configured)
    })
}

pub(crate) fn parsed_read_timeout(parsed: &ParsedRequest, configured: Duration) -> Duration {
    // Summing also bounds serial chains and parallel batches that run in
    // bounded waves. The parser admits at most 100 operations: at most
    // 3,000 seconds of intentional waiting plus the five-second margin.
    let wait_ms: u64 = parsed.ops.iter().map(inbox_wait_ms).sum();
    widened(configured, wait_ms)
}

/// One op's own read deadline under ADR-099 Amendment 8: what [`parsed_read_timeout`]
/// gives a request holding that op alone.
pub(crate) fn op_read_timeout(op: &ParsedOp, configured: Duration) -> Duration {
    widened(configured, inbox_wait_ms(op))
}

/// The intentional wait an op asks for: a `comm.inbox` op's `wait_ms`, 0 for anything else.
fn inbox_wait_ms(op: &ParsedOp) -> u64 {
    if op.tool != "comm.inbox" {
        return 0;
    }
    #[cfg(feature = "pack-comm")]
    let max_wait = khive_pack_comm::handlers::MAX_INBOX_WAIT_MS;
    // A client may forward a comm request to another server even when its own
    // binary does not link comm. Reserve the transport allowance in that case too.
    #[cfg(not(feature = "pack-comm"))]
    let max_wait = 30_000;
    match op.args.get("wait_ms") {
        Some(ArgValue::Value(value)) => value.as_u64().filter(|ms| *ms <= max_wait).unwrap_or(0),
        // A chain reference is not resolved until dispatch. Reserve the
        // handler's maximum valid wait without trusting the future value.
        Some(ArgValue::PrevRef { .. }) => max_wait,
        _ => 0,
    }
}

fn widened(configured: Duration, wait_ms: u64) -> Duration {
    if wait_ms == 0 {
        configured
    } else {
        configured.max(Duration::from_millis(wait_ms) + LONG_POLL_MARGIN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_poll_allowance_is_bounded_by_the_handler_and_parser_contracts() {
        let base = Duration::from_secs(30);
        for ops in [
            "stats()",
            "comm.inbox()",
            "comm.inbox(wait_ms=0)",
            "comm.inbox(wait_ms=30001)",
            "comm.inbox(wait_ms=null)",
            "invalid(",
        ] {
            assert_eq!(read_timeout(ops, base), base, "{ops}");
        }
        assert_eq!(
            read_timeout("comm.inbox(wait_ms=30000)", base),
            Duration::from_secs(35)
        );
        assert_eq!(
            read_timeout(
                "comm.inbox(wait_ms=30000) | comm.inbox(wait_ms=$prev.wait_ms)",
                base
            ),
            Duration::from_secs(65)
        );
        assert_eq!(
            read_timeout("comm.inbox(wait_ms=30000)", Duration::from_secs(90)),
            Duration::from_secs(90)
        );
        let batch = format!(
            "[{}]",
            vec!["comm.inbox(wait_ms=30000)"; khive_request::MAX_OPS].join(",")
        );
        assert_eq!(read_timeout(&batch, base), Duration::from_secs(3005));
    }

    #[test]
    fn an_ops_own_deadline_counts_its_own_wait_alone() {
        let base = Duration::from_secs(30);
        let parsed = parse_request(
            "[stats(), comm.inbox(wait_ms=30000), comm.inbox(wait_ms=20000), comm.inbox(wait_ms=30001)]",
        )
        .expect("batch parses");
        let own: Vec<Duration> = parsed
            .ops
            .iter()
            .map(|op| op_read_timeout(op, base))
            .collect();
        assert_eq!(
            own,
            [30, 35, 30, 30].map(Duration::from_secs),
            "each op: the setting, widened only for that op's own valid wait"
        );
        // The request as a whole still sums every op's wait.
        assert_eq!(parsed_read_timeout(&parsed, base), Duration::from_secs(55));
        assert_eq!(
            op_read_timeout(&parsed.ops[1], Duration::from_secs(90)),
            Duration::from_secs(90)
        );
    }

    #[cfg(unix)]
    #[test]
    fn replay_uses_operation_access_for_every_operation() {
        for ops in [
            "comm.inbox()",
            "get(id=\"x\")",
            "[list(), get(id=\"x\")]",
            "stats() | comm.unread()",
        ] {
            assert!(read_replay_safe(ops), "{ops}");
        }
        for ops in [
            "comm.read(id=\"x\")",
            "apply_changeset(delta=\"original complete delta\")",
            "memory.recall(query=\"x\")",
            "search(query=\"x\")",
            "tool.check(tool=\"x\")",
            "[list(), search(query=\"x\")]",
            "comm.send(to=\"x\", content=\"x\")",
            "[stats(), comm.mark_read(ids=[])]",
            "stats() | unknown.read()",
            "invalid(",
            "[]",
        ] {
            assert!(!read_replay_safe(ops), "{ops}");
        }
    }
}
