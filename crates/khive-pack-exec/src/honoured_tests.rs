//! Honoured networked runs (ADR-181 Amendment 13 Decision items 5 and 6,
//! Amendment 14 item 1). The first test reads the host's identity and runs on
//! every host. Every other test runs a tool, and a run checks for the sandbox
//! backend before it reaches the staging seam, so a run on a host without
//! `sandbox-exec` is refused there; those tests are macOS only, including the
//! ones that hold or fail the launch through the seam, and the hosted macOS
//! job is their acceptance.

#[cfg(target_os = "macos")]
use super::super::staging::seams::Pause;
use super::*;
use crate::sandbox as profiles;
#[cfg(target_os = "macos")]
use crate::sandbox::OUTBOUND_RULES;
#[cfg(target_os = "macos")]
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "macos")]
use std::time::Duration;

/// A shell script that prints `marker`, then tries a write into its own
/// directory and one into its working directory, the run directory, and
/// prints which passed.
#[cfg(target_os = "macos")]
fn script(marker: &str) -> String {
    format!(
        "#!/bin/sh\n\
         echo {marker}\n\
         if : > \"$(dirname \"$0\")/written\" 2>/dev/null; then echo stage-writable; else echo stage-refused; fi\n\
         if : > ran 2>/dev/null; then echo run-writable; else echo run-refused; fi\n"
    )
}

/// The `(subpath "...")` roots a profile line names.
#[cfg(target_os = "macos")]
fn subpaths(line: &str) -> Vec<PathBuf> {
    line.split("(subpath \"")
        .skip(1)
        .map(|rest| PathBuf::from(&rest[..rest.find('"').unwrap()]))
        .collect()
}

/// Wait until a run reaches `pause`.
#[cfg(target_os = "macos")]
async fn reached(pause: &Pause) {
    for _ in 0..3000 {
        if pause.entered() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the run never reached the pause before the spawn");
}

#[cfg(target_os = "macos")]
impl Fixture {
    /// Make `path` an executable file holding `text`; returns its digest.
    fn write_program(&self, path: &Path, text: &str) -> String {
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        blake3::hash(text.as_bytes()).to_hex().to_string()
    }

    /// The tool registered at `path`, declaring network with `pinned` as its
    /// executable digest, granted to the agent.
    async fn networked_at(&self, path: &Path, pinned: &str) {
        self.register_path("write", path).await;
        self.declare(Some(json!("outbound")), Some(json!(pinned)))
            .await;
        self.grant(AGENT).await;
    }

    /// exec.run of the tool by the agent, naming itself, over an empty tree.
    async fn run_tool(&self, args: Value, timeout_s: Option<f64>) -> Result<Value, String> {
        let tree = self
            .ok_as(Some(OWNER), "exec.tree", json!({ "entries": [] }))
            .await;
        let mut params = json!({
            "tree": tree["tree"], "tool": TOOL, "actor": AGENT, "args": args,
        });
        if let Some(timeout_s) = timeout_s {
            params["timeout_s"] = json!(timeout_s);
        }
        self.call_as(Some(AGENT), "exec.run", params).await
    }

    async fn blob_text(&self, reference: &Value) -> String {
        use base64::Engine;
        let blob = self
            .ok_as(Some(OWNER), "blob.get", json!({ "content_ref": reference }))
            .await;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(blob["bytes"].as_str().unwrap())
            .unwrap();
        String::from_utf8(bytes).unwrap()
    }

    /// The staging directory of the run `receipt` names.
    fn stage_of(&self, receipt: &Value) -> PathBuf {
        self.root
            .join(format!("{}.stage", receipt["id"].as_str().unwrap()))
    }

    /// The staging directories under the exec root.
    fn stages(&self) -> Vec<String> {
        std::fs::read_dir(&self.root)
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|name| name.ends_with(".stage"))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The profile of the run `receipt` names, rendered again from the host's
    /// identity, with `staged` added to the read roots.
    async fn rerender(&self, receipt: &Value, staged: Option<&Path>, outbound: bool) -> String {
        let identity = self.ok_as(None, "exec.identity", json!({})).await;
        let paths = |key: &str| -> Vec<PathBuf> {
            identity[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|path| PathBuf::from(path.as_str().unwrap()))
                .collect()
        };
        let mut reads = paths("read_roots");
        reads.extend(staged.map(Path::to_path_buf));
        let run_dir = self.root.join(receipt["id"].as_str().unwrap());
        profiles::render_profile_for_tool(
            &run_dir,
            &reads,
            &paths("cache_roots"),
            &paths("never"),
            None,
            outbound,
        )
    }
}

/// Arm 54: `exec.identity` reports a template digest for each template, and
/// they differ.
#[tokio::test]
async fn identity_reports_the_digest_of_each_template() {
    let f = Fixture::new(on());
    let identity = f.ok_as(None, "exec.identity", json!({})).await;
    assert_eq!(
        identity["profile_template_digest"],
        profiles::template_digest(),
        "{identity}"
    );
    assert_eq!(
        identity["profile_template_digest_outbound"],
        profiles::template_digest_outbound(),
        "{identity}"
    );
    assert_ne!(
        identity["profile_template_digest"], identity["profile_template_digest_outbound"],
        "{identity}"
    );
}

/// Arms 54 and 61, and cleanup after a failed launch: an honoured run's
/// profile is the outbound template with the staging directory as a read
/// root, and no writable root contains that directory; the receipt records
/// the declaration, the honoured decision and the staged digest; the program
/// handed to `sandbox-exec` is the staged copy. The launch fails through the
/// seam, and nothing is left under the exec root, the staging directory
/// included.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_honoured_run_renders_the_outbound_template_over_its_staged_copy() {
    let f = Fixture::new(on());
    let pinned = f.write_program(&f.binary, &script("approved"));
    f.networked_at(&f.binary, &pinned).await;
    f.staging.fail_spawn.store(true, SeqCst);
    let out = f.run_tool(json!([]), None).await.unwrap();
    let receipt = &out["receipt"];
    assert_eq!(receipt["denied"], false, "{receipt}");
    assert!(
        receipt["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("the launch failed (a test seam)")),
        "{receipt}"
    );
    let sandbox = &receipt["sandbox"];
    assert_eq!(sandbox["network_declared"], true, "{receipt}");
    assert_eq!(sandbox["network_honoured"], true, "{receipt}");
    assert_eq!(sandbox["tool_binary_digest"], pinned, "{receipt}");
    let stage = f.stage_of(receipt);
    assert_eq!(
        *f.staging.spawned.lock().unwrap(),
        [stage.join("executable")]
    );
    let profile = f.blob_text(&receipt["profile_ref"]).await;
    assert_eq!(profile, f.rerender(receipt, Some(&stage), true).await);
    assert!(profile.ends_with(OUTBOUND_RULES), "{profile}");
    let reads = profile
        .lines()
        .find(|line| line.starts_with("(allow file-read* "))
        .unwrap();
    assert!(
        subpaths(reads).contains(&stage),
        "the staging directory is a read root: {reads}"
    );
    for line in profile
        .lines()
        .filter(|line| line.contains("file-write") || line.contains("network-bind"))
    {
        for root in subpaths(line) {
            assert!(
                !stage.starts_with(&root),
                "{} contains the staging directory: {line}",
                root.display()
            );
        }
    }
    assert!(f.stages().is_empty(), "left: {:?}", f.stages());
    f.assert_root_empty();
}

/// Arm 55: a granted row without `network` gets the template without
/// network, records both fields false, and its registered path is the
/// program `sandbox-exec` is given.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_run_without_network_renders_the_template_without_network() {
    let f = Fixture::new(on());
    f.register("write").await;
    f.grant(AGENT).await;
    f.staging.fail_spawn.store(true, SeqCst);
    let out = f.run_tool(json!([]), None).await.unwrap();
    let receipt = &out["receipt"];
    assert_eq!(receipt["sandbox"]["network_declared"], false, "{receipt}");
    assert_eq!(receipt["sandbox"]["network_honoured"], false, "{receipt}");
    assert_eq!(
        *f.staging.spawned.lock().unwrap(),
        std::slice::from_ref(&f.binary)
    );
    let profile = f.blob_text(&receipt["profile_ref"]).await;
    assert_eq!(profile, f.rerender(receipt, None, false).await);
    for rule in OUTBOUND_RULES.lines() {
        assert!(!profile.contains(rule), "{rule}: {profile}");
    }
    assert!(f.stages().is_empty());
}

/// Cleanup on a cancelled run: a run held after the comparison and before
/// the spawn, whose request is dropped there, leaves no staging directory.
/// The directory existed while the run was held (the control).
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_cancelled_run_leaves_no_staging_directory() {
    let f = Fixture::new(on());
    let pinned = f.write_program(&f.binary, &script("approved"));
    f.networked_at(&f.binary, &pinned).await;
    let pause = Pause::new();
    *f.staging.before_spawn.lock().unwrap() = Some(Arc::clone(&pause));
    let held = async {
        reached(&pause).await;
        f.stages()
    };
    let during = tokio::select! {
        result = f.run_tool(json!([]), None) => panic!("the run passed the pause: {result:?}"),
        stages = held => stages,
    };
    assert_eq!(during.len(), 1, "staged while held: {during:?}");
    assert!(f.stages().is_empty(), "left: {:?}", f.stages());
    // Nothing waits on the pause any more.
    pause.release();
}

/// A run that succeeded honoured: exit 0, both fields true, and no staging
/// directory left.
#[cfg(target_os = "macos")]
async fn honoured(f: &Fixture, timeout_s: Option<f64>) -> Value {
    let out = f
        .run_tool(json!([]), timeout_s)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let receipt = out["receipt"].clone();
    assert_eq!(receipt["sandbox"]["network_declared"], true, "{receipt}");
    assert_eq!(receipt["sandbox"]["network_honoured"], true, "{receipt}");
    assert!(f.stages().is_empty(), "left: {:?}", f.stages());
    receipt
}

/// Arm 61: an honoured run executes its staged copy. It prints the approved
/// marker; its write into the staging directory is refused while its write
/// into the run directory succeeds (the control); its receipt names the
/// stored digest; the staging directory is gone after the run. Bytes changed
/// before a run are refused naming both digests, with nothing left under the
/// exec root, and the pinned bytes put back run honoured again.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_honoured_run_executes_its_staged_copy() {
    let f = Fixture::new(on());
    let pinned = f.write_program(&f.binary, &script("approved"));
    f.networked_at(&f.binary, &pinned).await;
    let receipt = honoured(&f, None).await;
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    assert_eq!(receipt["success"], true, "{receipt}");
    assert_eq!(
        receipt["sandbox"]["tool_binary_digest"], pinned,
        "{receipt}"
    );
    let stdout = f.blob_text(&receipt["stdout_ref"]).await;
    for expected in ["approved", "stage-refused", "run-writable"] {
        assert!(stdout.contains(expected), "{expected}: {stdout}");
    }
    assert!(!stdout.contains("stage-writable"), "{stdout}");

    let other = f.write_program(&f.binary, &script("other"));
    let error = f.run_tool(json!([]), None).await.unwrap_err();
    assert!(
        error.contains(UNHONOURED) && error.contains(&pinned) && error.contains(&other),
        "{error}"
    );
    f.assert_denied_receipt(AGENT, UNHONOURED).await;
    f.assert_root_empty();

    assert_eq!(f.write_program(&f.binary, &script("approved")), pinned);
    let receipt = honoured(&f, None).await;
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    assert!(f
        .blob_text(&receipt["stdout_ref"])
        .await
        .contains("approved"));
}

/// Arm 61: a run held after the comparison and before the spawn, while the
/// registered file is replaced by a program printing another marker, prints
/// the approved marker and records the stored digest.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_file_replaced_after_the_comparison_is_not_what_runs() {
    let f = Fixture::new(on());
    let pinned = f.write_program(&f.binary, &script("approved"));
    f.networked_at(&f.binary, &pinned).await;
    let pause = Pause::new();
    *f.staging.before_spawn.lock().unwrap() = Some(Arc::clone(&pause));
    let (out, ()) = tokio::join!(f.run_tool(json!([]), None), async {
        reached(&pause).await;
        f.write_program(&f.binary, &script("replaced"));
        pause.release();
    });
    let out = out.unwrap();
    let receipt = &out["receipt"];
    assert_eq!(
        receipt["sandbox"]["tool_binary_digest"], pinned,
        "{receipt}"
    );
    let stdout = f.blob_text(&receipt["stdout_ref"]).await;
    assert!(stdout.contains("approved"), "{stdout}");
    assert!(!stdout.contains("replaced"), "{stdout}");
    assert!(f.stages().is_empty(), "left: {:?}", f.stages());
}

/// Arm 61, the in-place exception: a plain path on the root snapshot runs
/// there, and its profile lists no staging directory. A link to that file
/// and the same file named through a `..` component are staged; whether a
/// staged copy of a platform binary launches is printed, not asserted, since
/// such a copy can be killed at launch.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_root_snapshot_path_runs_in_place_and_its_aliases_are_staged() {
    let system = Path::new("/usr/bin/true");
    let pinned = blake3::hash(&std::fs::read(system).unwrap())
        .to_hex()
        .to_string();
    let f = Fixture::new(on());
    f.networked_at(system, &pinned).await;
    let receipt = honoured(&f, None).await;
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    assert_eq!(
        receipt["sandbox"]["tool_binary_digest"], pinned,
        "{receipt}"
    );
    assert_eq!(*f.staging.branches.lock().unwrap(), ["in_place"]);
    assert_eq!(*f.staging.spawned.lock().unwrap(), [system.to_path_buf()]);
    let profile = f.blob_text(&receipt["profile_ref"]).await;
    assert!(!profile.contains(".stage"), "{profile}");

    for alias in ["link", "/usr/bin/../bin/true"] {
        let f = Fixture::new(on());
        let path = if alias == "link" {
            let link = f.root.with_file_name("true-link");
            std::os::unix::fs::symlink(system, &link).unwrap();
            link
        } else {
            PathBuf::from(alias)
        };
        f.networked_at(&path, &pinned).await;
        let receipt = honoured(&f, None).await;
        assert_ne!(*f.staging.branches.lock().unwrap(), ["in_place"], "{alias}");
        assert_eq!(
            *f.staging.spawned.lock().unwrap(),
            [f.stage_of(&receipt).join("executable")],
            "{alias}"
        );
        eprintln!(
            "staged {alias}: exit_code {} exit_signal {}",
            receipt["exit_code"], receipt["exit_signal"]
        );
    }
}

/// Arm 61, the writable-prefix `..` row: a path that reaches a root-snapshot
/// file through `..` after a directory inside a cache root, which every run
/// can write, is staged. Held after the comparison, the test replaces that
/// directory with a link under which the same path string reaches a program
/// printing another marker, and resumes; the marker is absent.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_prefix_replaced_after_the_comparison_is_not_what_runs() {
    let system = Path::new("/usr/bin/true");
    let pinned = blake3::hash(&std::fs::read(system).unwrap())
        .to_hex()
        .to_string();
    let f = Fixture::configured(on(), false, true);
    let cache = f.root.with_file_name("cache");
    let prefix = cache.join("p");
    std::fs::create_dir(&prefix).unwrap();
    let depth = cache.components().count() - 1;
    let registered = format!(
        "{}/..{}/usr/bin/true",
        prefix.display(),
        "/..".repeat(depth)
    );
    assert_eq!(
        std::fs::canonicalize(&registered).unwrap(),
        system,
        "{registered}"
    );
    // Under the link, `p/..` is `alt/a1/../a<depth>`, `depth` more steps up
    // is `alt`, and the path reaches `alt/usr/bin/true`.
    let alt = cache.join("alt");
    let mut target = alt.clone();
    for step in 1..=depth {
        target.push(format!("a{step}"));
    }
    target.push("q");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(alt.join("usr/bin")).unwrap();
    let other = alt.join("usr/bin/true");
    f.write_program(&other, &script("replaced"));
    f.networked_at(Path::new(&registered), &pinned).await;
    let pause = Pause::new();
    *f.staging.before_spawn.lock().unwrap() = Some(Arc::clone(&pause));
    let (out, ()) = tokio::join!(f.run_tool(json!([]), None), async {
        reached(&pause).await;
        std::fs::remove_dir(&prefix).unwrap();
        std::os::unix::fs::symlink(&target, &prefix).unwrap();
        assert_eq!(std::fs::canonicalize(&registered).unwrap(), other);
        pause.release();
    });
    let out = out.unwrap();
    let receipt = &out["receipt"];
    assert_ne!(*f.staging.branches.lock().unwrap(), ["in_place"]);
    let stdout = f.blob_text(&receipt["stdout_ref"]).await;
    assert!(!stdout.contains("replaced"), "{stdout}");
    eprintln!(
        "staged {registered}: exit_code {} exit_signal {}",
        receipt["exit_code"], receipt["exit_signal"]
    );
    assert!(f.stages().is_empty(), "left: {:?}", f.stages());
}

/// Cleanup on later returns: a run that times out leaves no staging
/// directory, and a kept run keeps its run directory and leaves none.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_timed_out_or_kept_run_leaves_no_staging_directory() {
    let f = Fixture::new(on());
    let pinned = f.write_program(&f.binary, "#!/bin/sh\nsleep 30\n");
    f.networked_at(&f.binary, &pinned).await;
    let receipt = honoured(&f, Some(1.0)).await;
    assert_eq!(receipt["timed_out"], true, "{receipt}");

    let f = Fixture::configured(on(), true, false);
    let pinned = f.write_program(&f.binary, &script("approved"));
    f.networked_at(&f.binary, &pinned).await;
    let receipt = honoured(&f, None).await;
    assert_eq!(receipt["exit_code"], 0, "{receipt}");
    let run_dir = f.root.join(receipt["id"].as_str().unwrap());
    assert!(run_dir.join("ran").is_file(), "the kept run directory");
}

/// Arm 55: a granted row without `network` runs under the template without
/// network, and its connect to a loopback listener is refused as in
/// Acceptance 4, beside an unsandboxed control that connects.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_run_without_network_is_refused_a_connection() {
    const PROBE: &str = r#"
        use Socket qw(AF_INET SOCK_STREAM pack_sockaddr_in inet_aton);
        use Errno qw(EPERM EACCES);
        socket(my $socket, AF_INET, SOCK_STREAM, 0) or exit 43;
        my $address = pack_sockaddr_in($ARGV[0], inet_aton("127.0.0.1"));
        if (connect($socket, $address)) { exit 41; }
        my $error = 0 + $!;
        exit($error == EPERM || $error == EACCES ? 42 : 44);
    "#;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let control = std::process::Command::new("/usr/bin/perl")
        .args(["-e", PROBE, port.as_str()])
        .output()
        .unwrap();
    assert_eq!(control.status.code(), Some(41), "{control:?}");

    let f = Fixture::new(on());
    f.register_path("write", Path::new("/usr/bin/perl")).await;
    f.grant(AGENT).await;
    let out = f.run_tool(json!(["-e", PROBE, port]), None).await.unwrap();
    let receipt = &out["receipt"];
    assert_eq!(receipt["exit_code"], 42, "{receipt}");
    assert_eq!(receipt["sandbox"]["network_declared"], false, "{receipt}");
    assert_eq!(receipt["sandbox"]["network_honoured"], false, "{receipt}");
}

#[cfg(target_os = "macos")]
#[path = "reach_tests.rs"]
mod reach_tests;
