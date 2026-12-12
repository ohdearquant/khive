//! `git.pr_update_branch` (ADR-182 Amendment 42): ask the platform to merge a pull request's
//! base into its head branch, and commit the receipt only when a later read shows that merge.
//!
//! The verb reaches this module from `change_pr` after the shared checks of Amendment 17: the
//! allowlist, caller policy, credential, platform account, repository identity, the pull request
//! read, the `expected_head` comparison, the open state and the opener. The platform answers the
//! request with 202 before it acts, so the reply proves nothing. The receipt is committed only
//! when a re-read shows a new head whose two parents are `expected_head` and the base commit that
//! same read reports; everything else after the request was sent stays unknown.

use std::time::Duration;

use serde_json::{json, Value};

use super::pr_edit::Opened;
use super::{endpoint, observed_sha, oid};
use crate::local_handlers::Failure;
use crate::receipts::{self, Receipt};
use crate::remote_transport::ApiRequest;
use crate::GitPack;

/// When the pull request is read again, in seconds after the platform's reply. The reads stop at
/// the first one whose head is not `expected_head`. A read still running when the next slot
/// passes delays the later reads and skips none, so with every platform call taking its whole
/// limit the handler holds a request 421 seconds after sending the update; the test below pins
/// that number and the verb's documentation states it.
pub(super) const REREAD_AT_SECS: [u64; 5] = [1, 2, 4, 8, 15];

/// The platform's answer to an update it has accepted and not yet applied.
const ACCEPTED: u16 = 202;

/// A head branch in another repository refuses `head_in_fork` before any write, as does a head
/// whose repository the platform no longer names.
pub(super) fn head_in_this_repository(opened: &Opened<'_>) -> Result<(), Failure> {
    if opened
        .pr
        .pointer("/head/repo/full_name")
        .and_then(Value::as_str)
        != Some(opened.target.slug.as_str())
    {
        return Err(Failure::refused("head_in_fork"));
    }
    Ok(())
}

/// The clock the reads are scheduled on.
#[cfg(not(test))]
mod clock {
    pub(super) use tokio::time::Instant;

    pub(super) fn now() -> Instant {
        Instant::now()
    }

    /// A slot already past returns at once.
    pub(super) async fn wait_until(at: Instant) {
        tokio::time::sleep_until(at).await;
    }
}

/// Tests schedule the reads on a virtual clock: a wait moves it forward to its slot, and a
/// platform call the test platform makes slow moves it by that call's time. Nothing sleeps.
#[cfg(test)]
pub(crate) mod clock {
    use std::cell::Cell;
    use std::time::Duration;

    thread_local! {
        static NOW: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    }

    pub(crate) type Instant = Duration;

    pub(crate) fn now() -> Instant {
        NOW.with(Cell::get)
    }

    /// As `tokio::time::sleep_until`: a slot already past returns at once.
    pub(crate) async fn wait_until(at: Instant) {
        NOW.with(|now| now.set(now.get().max(at)));
    }

    /// A platform call that takes `spent`.
    pub(crate) fn spend(spent: Duration) {
        NOW.with(|now| now.set(now.get() + spent));
    }
}

/// The parents a commit read reports, in order, or `None` when the read does not name them.
fn parents(commit: &Value) -> Option<Vec<String>> {
    commit
        .get("parents")?
        .as_array()?
        .iter()
        .map(|parent| {
            let sha = parent.get("sha")?.as_str()?;
            oid(sha).ok()?;
            Some(sha.to_ascii_lowercase())
        })
        .collect()
}

impl GitPack {
    /// Sends the one update request, then reads the pull request again on the schedule above.
    pub(super) async fn update_branch(
        &self,
        n: u64,
        expected: &str,
        authority: Value,
        receipt: &mut Receipt,
        opened: &Opened<'_>,
    ) -> Result<Value, Failure> {
        let slug = opened.target.slug.as_str();
        let mut result = json!({
            "repo": receipt.repo,
            "slug": slug,
            "number": n,
            "previous_head": expected,
            "authority": authority,
        });
        receipt.result = result.clone();
        receipts::persist(self.runtime(), receipt).await?;
        let (status, _) = self
            .remote_transport()
            .api_status_reported(
                opened.secret,
                ApiRequest {
                    method: "PUT",
                    path: endpoint(slug, &format!("pulls/{n}/update-branch")),
                    body: Some(json!({"expected_head_sha": expected})),
                },
            )
            .await
            .map_err(Failure::from)?;
        let replied = clock::now();
        // The request was sent; from here nothing but the parents check below commits.
        if status != ACCEPTED {
            receipt.result["remote_status"] = json!(status);
            return Err(Failure::unknown("remote_response"));
        }
        let mut last_head = Value::Null;
        for at in REREAD_AT_SECS {
            clock::wait_until(replied + Duration::from_secs(at)).await;
            // A read that fails is one of the five; the next one may still show the merge.
            let Ok(pr) = self
                .api(
                    opened.secret,
                    "GET",
                    endpoint(slug, &format!("pulls/{n}")),
                    None,
                )
                .await
            else {
                continue;
            };
            let Ok(head) = observed_sha(&pr, "/head/sha") else {
                continue;
            };
            last_head = json!(head);
            if head == expected {
                continue;
            }
            let base = observed_sha(&pr, "/base/sha").ok();
            let read = self
                .api(
                    opened.secret,
                    "GET",
                    endpoint(slug, &format!("commits/{head}")),
                    None,
                )
                .await
                .ok();
            let parents = read.as_ref().and_then(parents);
            result["head_sha"] = json!(head);
            result["base_sha"] = json!(base);
            let merged = match (&base, &parents) {
                (Some(base), Some(parents)) => {
                    parents.len() == 2 && parents[0] == expected && &parents[1] == base
                }
                _ => false,
            };
            if !merged {
                receipt.result = result.clone();
                receipt.result["parents"] = json!(parents);
                let mut failure = Failure::unknown("parents_mismatch");
                failure.detail = Some(format!(
                    "head {head}, base {}, parents {}",
                    base.as_deref().unwrap_or("unread"),
                    parents.map_or_else(|| "unread".to_string(), |parents| parents.join(" ")),
                ));
                return Err(failure);
            }
            return Ok(result);
        }
        receipt.result["last_read_head"] = last_head.clone();
        let mut failure = Failure::unknown("head_not_moved");
        failure.detail = Some(format!(
            "head last read {}",
            last_head.as_str().unwrap_or("unread")
        ));
        Err(failure)
    }
}

#[cfg(test)]
mod tests {
    use super::{parents, REREAD_AT_SECS};
    use crate::remote_transport::CALL_SECONDS;
    use serde_json::json;

    #[test]
    fn the_handler_holds_a_request_at_most_421_seconds_after_it_sends_the_update() {
        // Every call takes the transport's whole limit: the update request, then reads that fall
        // behind their slots and run back to back, then the read of the moved head's commit.
        let mut reads_end = 0;
        for at in REREAD_AT_SECS {
            reads_end = reads_end.max(at) + CALL_SECONDS;
        }
        assert_eq!(reads_end, 301);
        assert_eq!(CALL_SECONDS + reads_end + CALL_SECONDS, 421);
    }

    #[test]
    fn five_reads_at_one_two_four_eight_and_fifteen_seconds() {
        assert_eq!(REREAD_AT_SECS, [1, 2, 4, 8, 15]);
        assert!(REREAD_AT_SECS.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(REREAD_AT_SECS.iter().all(|at| *at <= 30));
    }

    #[test]
    fn parents_are_read_in_order_and_a_malformed_one_reads_as_none() {
        let a = "a".repeat(40);
        let b = "B".repeat(40);
        assert_eq!(
            parents(&json!({"parents":[{"sha":a},{"sha":b}]})),
            Some(vec![a.clone(), "b".repeat(40)])
        );
        assert_eq!(parents(&json!({"parents":[]})), Some(vec![]));
        for commit in [
            json!({}),
            json!({"parents":null}),
            json!({"parents":[{"sha":"abc"}]}),
            json!({"parents":[{"sha":a}, {}]}),
        ] {
            assert_eq!(parents(&commit), None, "{commit}");
        }
    }
}
