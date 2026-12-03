//! The executable a networked run executes (ADR-181 Amendment 14 item 1),
//! driven through the verb registry. The staging seam moves the budget
//! clock, holds the work at named points, lowers the byte budget and turns
//! clones off. Every run here is refused before a child would be spawned.

use super::super::staging::seams::{Hold, ManualClock};
use super::super::staging::Point;
use super::*;
use std::io::Write;
use std::time::Duration;

/// The budget of every run here: the default digest timeout.
const DEADLINE: Duration =
    Duration::from_secs(khive_runtime::engine_config::DEFAULT_EXEC_BINARY_DIGEST_TIMEOUT_S);
const TIME_LIMIT: &str = "binary_digest_time_limit";
const BYTE_LIMIT: &str = "binary_digest_byte_limit";

/// A granted fixture whose staging budget runs on a clock the test moves,
/// with clones available or not.
async fn on_manual_clock(clones: bool) -> (Fixture, Arc<ManualClock>) {
    let f = granted(on()).await;
    let clock = ManualClock::new();
    *f.staging.clock.lock().unwrap() = Some(Arc::clone(&clock));
    f.staging.clones_unavailable.store(!clones, SeqCst);
    (f, clock)
}

/// Wait until the work reaches `hold`.
async fn entered(hold: &Hold) {
    for _ in 0..3000 {
        if hold.entered() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the work never reached the hold");
}

/// A budget refusal with `code`, before the tree is read, recorded on a
/// denied receipt with no sandbox and no output tree. Once the worker has
/// finished nothing is left under the exec root. Returns the detail.
async fn assert_budget_refusal(f: &Fixture, error: &RuntimeError, code: &str) -> Value {
    let (refused, detail) = refusal_of(error);
    assert_eq!(refused, code, "{error}");
    assert!(!error.to_string().contains("tree:"), "{error}");
    f.staging.worker_done().await;
    f.assert_root_empty();
    let receipt = f.receipt(AGENT).await;
    assert_eq!(receipt["refusal"]["code"], code, "{receipt}");
    assert_eq!(receipt["denied"], true, "{receipt}");
    assert_eq!(receipt["sandbox"], Value::Null, "{receipt}");
    assert_eq!(receipt["tree_out"], Value::Null, "{receipt}");
    detail
}

/// A staged copy that matches the stored digest, made by a clone or by a
/// byte copy, goes on to the tree, and its staging directory is removed
/// with the tree load's refusal.
#[tokio::test]
async fn a_matching_clone_or_byte_copy_goes_on_to_the_tree() {
    for clones in [true, false] {
        let f = granted(on()).await;
        f.staging.clones_unavailable.store(!clones, SeqCst);
        let error = f.refused(Some(AGENT), AGENT).await;
        f.assert_reaches_tree(&error, AGENT, 1).await;
        let made = f.staging.branches.lock().unwrap().clone();
        let expected = if clones && cfg!(target_os = "macos") {
            "clone"
        } else {
            "copy"
        };
        assert_eq!(made, [expected], "clones available: {clones}");
    }
}

/// A file whose bytes changed after the row pinned them is refused naming
/// `executable_digest` and both digests, before the tree is read, and its
/// staged copy goes with the refusal. The pinned bytes put back pass again.
#[tokio::test]
async fn changed_bytes_are_refused_naming_both_digests() {
    let f = granted(on()).await;
    let other: &[u8] = b"other bytes";
    std::fs::write(&f.binary, other).unwrap();
    let changed = blake3::hash(other).to_hex().to_string();
    let error = f.refused(Some(AGENT), AGENT).await;
    let text = error.to_string();
    assert!(text.contains(UNHONOURED), "{text}");
    assert!(
        text.contains("does not match its executable_digest"),
        "{text}"
    );
    assert!(
        text.contains(&file_digest()) && text.contains(&changed),
        "{text}"
    );
    assert!(!text.contains("tree:"), "{text}");
    let (_, detail) = refusal_of(&error);
    assert_eq!(
        detail["stored_executable_digest"],
        file_digest(),
        "{detail}"
    );
    assert_eq!(detail["executable_digest"], changed, "{detail}");
    assert_eq!(f.digests.load(SeqCst), 1);
    f.assert_root_empty();
    f.assert_denied_receipt(AGENT, UNHONOURED).await;

    std::fs::write(&f.binary, CONTENT).unwrap();
    let error = f.refused(Some(AGENT), AGENT).await;
    f.assert_reaches_tree(&error, AGENT, 2).await;
}

/// A source over the byte budget is refused `binary_digest_byte_limit`: a
/// byte copy reads the budget and one byte and no more, a clone is refused
/// by the digest of the copy. Nothing staged is left.
#[tokio::test]
async fn a_source_over_the_byte_budget_is_refused() {
    for clones in [true, false] {
        let f = granted(on()).await;
        *f.staging.max_bytes.lock().unwrap() = Some(4);
        f.staging.clones_unavailable.store(!clones, SeqCst);
        let error = f.refused(Some(AGENT), AGENT).await;
        let detail = assert_budget_refusal(&f, &error, BYTE_LIMIT).await;
        assert_eq!(detail["byte_cap"], 4, "{detail}");
        assert_eq!(detail["bytes_read"], 5, "{detail}");
        let copied = f.staging.source_bytes.load(SeqCst);
        if !clones {
            assert_eq!(copied, 5, "the copy stops at the budget and one byte");
        }
        assert!(copied <= 5, "read {copied} bytes of the source");
    }
}

/// A source a writer extends while the copy is held is refused once the
/// copy passes the budget, having read the budget and one byte.
#[tokio::test]
async fn a_source_extended_during_the_copy_is_refused_at_the_budget() {
    let f = granted(on()).await;
    *f.staging.max_bytes.lock().unwrap() = Some(100);
    f.staging.clones_unavailable.store(true, SeqCst);
    let hold = f.staging.hold_at(Point::CopyRead);
    let binary = f.binary.clone();
    let (error, ()) = tokio::join!(f.refused(Some(AGENT), AGENT), async {
        entered(&hold).await;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&binary)
            .unwrap();
        file.write_all(&[b'x'; 1000]).unwrap();
        hold.release();
    });
    let detail = assert_budget_refusal(&f, &error, BYTE_LIMIT).await;
    assert_eq!(f.staging.source_bytes.load(SeqCst), 101);
    assert_eq!(detail["bytes_read"], 101, "{detail}");
}

/// The points the work can be held at, with clones available or not.
const HELD: [(Point, bool); 10] = [
    (Point::Open, true),
    (Point::Clone, true),
    (Point::CloneDone, true),
    (Point::CopyRead, false),
    (Point::FinalStagedRead, false),
    (Point::FinalStagedRead, true),
    (Point::Finalize, false),
    (Point::Finalize, true),
    (Point::Handoff, false),
    (Point::Handoff, true),
];

/// `HELD` less the points this platform's staging never reaches: a clone is
/// made on macOS only.
fn held() -> impl Iterator<Item = (Point, bool)> {
    HELD.into_iter()
        .filter(|(point, _)| *point != Point::CloneDone || cfg!(target_os = "macos"))
}

/// With the work held at any point, the owner refuses at the deadline
/// without waiting for the worker, and the staging directory goes once the
/// held worker lets go.
#[tokio::test]
async fn the_owner_refuses_at_the_deadline_wherever_the_work_is_held() {
    for (point, clones) in held() {
        let (f, clock) = on_manual_clock(clones).await;
        let hold = f.staging.hold_at(point);
        let started = std::time::Instant::now();
        let (error, ()) = tokio::join!(f.refused(Some(AGENT), AGENT), async {
            entered(&hold).await;
            clock.set(DEADLINE);
        });
        // A hold lets go by itself after 30 seconds; an owner that waited
        // for the worker returns only after that.
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{point:?}: the owner waited for the held worker"
        );
        assert_eq!(
            f.staging.workers_finished.load(SeqCst),
            0,
            "{point:?}: refused while the worker is held"
        );
        hold.release();
        let detail = assert_budget_refusal(&f, &error, TIME_LIMIT).await;
        assert_eq!(detail["time_cap_ms"], 10_000, "{point:?}: {detail}");
        assert!(
            detail["elapsed_ms"].as_u64().unwrap() >= 10_000,
            "{point:?}: {detail}"
        );
    }
}

/// The worker checks the budget after each step itself: held at a point
/// while the clock passes the deadline, it refuses, even when the owner
/// reads the clock before the deadline again once the worker is done.
#[tokio::test]
async fn the_worker_refuses_a_step_that_ends_past_the_deadline() {
    for (point, clones) in held() {
        if point == Point::Handoff {
            continue;
        }
        let (f, clock) = on_manual_clock(clones).await;
        f.staging.owner_waits_for_worker.store(true, SeqCst);
        let hold = f.staging.hold_at(point);
        let handoff = f.staging.hold_at(Point::Handoff);
        let (error, ()) = tokio::join!(f.refused(Some(AGENT), AGENT), async {
            entered(&hold).await;
            clock.set(DEADLINE);
            hold.release();
            entered(&handoff).await;
            // Every check of the worker is behind it: the owner's own read
            // alone would now admit.
            clock.set(Duration::ZERO);
            handoff.release();
        });
        assert_budget_refusal(&f, &error, TIME_LIMIT).await;
    }
}

/// A result handed over before the deadline, by a clone or a byte copy, is
/// admitted only when the owner's own read of the clock is before the
/// deadline: at the deadline it is refused, a millisecond before it the run
/// goes on to the tree.
#[tokio::test]
async fn a_ready_result_is_admitted_only_before_the_deadline() {
    for (at, admitted, clones) in [
        (DEADLINE, false, true),
        (DEADLINE, false, false),
        (DEADLINE - Duration::from_millis(1), true, true),
        (DEADLINE - Duration::from_millis(1), true, false),
    ] {
        let (f, clock) = on_manual_clock(clones).await;
        *f.staging.owner_until.lock().unwrap() = Some(at);
        f.staging.owner_waits_for_worker.store(true, SeqCst);
        let (error, ()) = tokio::join!(f.refused(Some(AGENT), AGENT), async {
            f.staging.worker_done().await;
            clock.set(at);
        });
        if admitted {
            f.assert_reaches_tree(&error, AGENT, 1).await;
        } else {
            assert_budget_refusal(&f, &error, TIME_LIMIT).await;
        }
    }
}

/// The copy-then-digest case, in each staging branch. The open is delayed
/// and completes before the deadline set before it; the copy, a byte copy or
/// a clone in its place, finishes before that deadline; the digest of the
/// staged copy would end past it by less than the copy took, so inside a
/// deadline restarted after the open or after the copy, or one that carries
/// the time left before the copy past its end. With the budget clock held at
/// the deadline set before the open, and the staged digest still held, the
/// run is refused before any further advance; the clock then moves to the
/// planned release and the digest completes.
#[tokio::test]
async fn a_digest_crossing_the_deadline_set_before_the_open_is_refused() {
    const OPENED: Duration = Duration::from_secs(2);
    const COPIED: Duration = Duration::from_secs(5);
    // Past the deadline by one second, less than the three the copy took.
    const RELEASED: Duration = Duration::from_secs(11);
    let branches: &[bool] = if cfg!(target_os = "macos") {
        &[false, true]
    } else {
        &[false]
    };
    for &clones in branches {
        let (f, clock) = on_manual_clock(clones).await;
        let open = f.staging.hold_at(Point::Open);
        let copy = f.staging.hold_at(if clones {
            Point::CloneDone
        } else {
            Point::CopyRead
        });
        let digest = f.staging.hold_at(Point::FinalStagedRead);
        let drive = async {
            entered(&open).await;
            clock.set(OPENED);
            open.release();
            entered(&copy).await;
            clock.set(COPIED);
            copy.release();
            entered(&digest).await;
            clock.set(DEADLINE);
        };
        let (error, ()) = tokio::time::timeout(Duration::from_secs(20), async {
            tokio::join!(f.refused(Some(AGENT), AGENT), drive)
        })
        .await
        .unwrap_or_else(|_| {
            panic!("clones {clones}: no refusal with the clock at the deadline set before the open")
        });
        assert_eq!(
            clock.now(),
            DEADLINE,
            "clones {clones}: refused before any advance"
        );
        assert_eq!(
            f.staging.workers_finished.load(SeqCst),
            0,
            "clones {clones}: refused while the staged digest is held"
        );
        clock.set(RELEASED);
        digest.release();
        let detail = assert_budget_refusal(&f, &error, TIME_LIMIT).await;
        assert_eq!(detail["time_cap_ms"], 10_000, "clones {clones}: {detail}");
        assert!(
            detail["elapsed_ms"].as_u64().unwrap() >= 10_000,
            "clones {clones}: {detail}"
        );
        assert!(
            detail.get("executable_digest").is_none(),
            "clones {clones}: no digest: {detail}"
        );
        let made = f.staging.branches.lock().unwrap().clone();
        assert_eq!(made, [if clones { "clone" } else { "copy" }]);
    }
}

/// A plain path on the read-only root snapshot runs in place. A path with
/// an empty, `.` or `..` component, a relative path, a symbolic link on the
/// way, and a file on the data volume do not.
#[cfg(target_os = "macos")]
#[test]
fn only_a_plain_path_on_the_root_snapshot_runs_in_place() {
    use super::super::staging::on_root_snapshot;
    assert!(on_root_snapshot("/usr/bin/true"));
    assert!(
        std::fs::symlink_metadata("/usr/bin/vi")
            .unwrap()
            .file_type()
            .is_symlink(),
        "the control is a link on the snapshot"
    );
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().canonicalize().unwrap().join("tool");
    std::fs::write(&data, b"tool").unwrap();
    let data = data.to_string_lossy().into_owned();
    for path in [
        "/usr/bin/../bin/true",
        "/usr/bin/./true",
        "/usr//bin/true",
        "/usr/bin/true/",
        "usr/bin/true",
        "",
        "/usr/bin/vi",
        "/etc/hosts",
        data.as_str(),
    ] {
        assert!(!on_root_snapshot(path), "{path:?}");
    }
}

/// On the Data volume: the directory that holds every home directory, and
/// `/usr/local` where the host has it, do not run in place. Each exists and
/// is no link, so only the mount check can refuse it. Inside an exec run
/// `/Users` is unreadable, so the hosted macOS job is its acceptance.
#[cfg(target_os = "macos")]
#[test]
fn a_path_on_the_data_volume_does_not_run_in_place() {
    use super::super::staging::on_root_snapshot;
    let mut data_volume = vec!["/Users"];
    if Path::new("/usr/local").exists() {
        data_volume.push("/usr/local");
    } else {
        eprintln!("no /usr/local on this host");
    }
    for path in data_volume {
        let metadata =
            std::fs::symlink_metadata(path).unwrap_or_else(|error| panic!("{path}: {error}"));
        assert!(!metadata.file_type().is_symlink(), "{path} is a link");
        assert!(!on_root_snapshot(path), "{path:?}");
    }
}

/// A file on the root snapshot is digested at its path and no staging
/// directory is made; a symbolic link to it from outside the snapshot is
/// staged from the file it resolves to.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_file_on_the_root_snapshot_is_digested_in_place() {
    let system = Path::new("/usr/bin/true");
    let pinned = blake3::hash(&std::fs::read(system).unwrap())
        .to_hex()
        .to_string();

    let f = Fixture::new(on());
    f.register_path("write", system).await;
    f.declare(Some(json!("outbound")), Some(json!(pinned)))
        .await;
    f.grant(AGENT).await;
    let error = f.refused(Some(AGENT), AGENT).await;
    assert!(error.to_string().contains("tree:"), "matched: {error}");
    assert_eq!(*f.staging.branches.lock().unwrap(), ["in_place"]);
    assert!(!f.root.exists(), "no staging directory: {error}");

    let f = Fixture::new(on());
    let link = f.root.with_file_name("true-link");
    std::os::unix::fs::symlink(system, &link).unwrap();
    f.register_path("write", &link).await;
    f.declare(Some(json!("outbound")), Some(json!(pinned)))
        .await;
    f.grant(AGENT).await;
    let error = f.refused(Some(AGENT), AGENT).await;
    assert!(error.to_string().contains("tree:"), "matched: {error}");
    assert_eq!(*f.staging.branches.lock().unwrap(), ["copy"]);
    assert!(f.root.is_dir(), "the link was staged under the exec root");
    f.assert_root_empty();
}
