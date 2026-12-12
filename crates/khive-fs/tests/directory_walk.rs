//! Behavior of the directory walk against real directories and symlinks.

#![cfg(unix)]

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

use khive_fs::directory_walk::{
    walk_to_directory, AncestorLinkCondition, AncestorLinkPolicy, AncestorLinkRefusal,
    AncestorWalkEndpoint, BudgetExhausted, LinkContext, LinkPolicy, ANCESTOR_LINK_BUDGET,
};
use khive_fs::fd_relative::stat_fd;

/// A scratch directory under the system temporary directory, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let name = format!("khive-fs-{label}-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    /// The scratch directory with every symlink in its own path resolved, so the only links
    /// below it are the ones a test creates.
    fn base(&self) -> PathBuf {
        std::fs::canonicalize(&self.0).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The device and inode that name a directory.
fn identity(file: &File) -> (libc::dev_t, libc::ino_t) {
    let stat = stat_fd(file).unwrap();
    (stat.st_dev, stat.st_ino)
}

/// The number of directories named below `/` in an absolute path with no `.` or `..`.
fn depth(path: &Path) -> usize {
    path.components().count() - 1
}

/// Accepts every link and records what the walk showed it.
#[derive(Default)]
struct Recording {
    before: Vec<(OsString, bool)>,
    after: Vec<OsString>,
}

impl LinkPolicy for Recording {
    fn before_follow(&mut self, ctx: &LinkContext<'_>) -> io::Result<()> {
        self.before.push((ctx.name.to_os_string(), ctx.is_last));
        Ok(())
    }

    fn after_read(&mut self, ctx: &LinkContext<'_>) -> io::Result<()> {
        self.after.push(ctx.name.to_os_string());
        Ok(())
    }
}

/// Accepts every link and counts the links whose target was read. It keeps no per-link state,
/// so a walk that never ends does not also grow without bound.
#[derive(Default)]
struct Counting {
    read: u32,
}

impl LinkPolicy for Counting {
    fn before_follow(&mut self, _ctx: &LinkContext<'_>) -> io::Result<()> {
        Ok(())
    }

    fn after_read(&mut self, _ctx: &LinkContext<'_>) -> io::Result<()> {
        self.read += 1;
        Ok(())
    }
}

/// Refuses every link with an error of its own.
struct Refusing;

impl LinkPolicy for Refusing {
    fn before_follow(&mut self, _ctx: &LinkContext<'_>) -> io::Result<()> {
        Err(io::Error::other("refused by test policy"))
    }
}

#[test]
fn accepted_ancestor_symlink_resolves_to_the_canonical_directory() {
    let scratch = Scratch::new("walk-accepted");
    let base = scratch.base();
    std::fs::create_dir_all(base.join("real/inner")).unwrap();
    symlink("real", base.join("link")).unwrap();
    let path = base.join("link/inner");
    let mut policy = Recording::default();

    let handles = walk_to_directory(&path, &mut policy, 8).unwrap();

    let canonical = File::open(std::fs::canonicalize(&path).unwrap()).unwrap();
    assert_eq!(identity(handles.last().unwrap()), identity(&canonical));
    // The anchor, each directory of `base`, then `real` and `inner`; the link is not a handle.
    assert_eq!(handles.len(), 1 + depth(&base) + 2);
    assert_eq!(policy.before, [(OsString::from("link"), false)]);
    assert_eq!(policy.after, [OsString::from("link")]);
}

#[test]
fn an_absolute_link_target_restarts_the_walk_at_the_root() {
    let scratch = Scratch::new("walk-absolute");
    let base = scratch.base();
    std::fs::create_dir_all(base.join("real/inner")).unwrap();
    symlink(base.join("real"), base.join("link")).unwrap();
    let mut policy = Recording::default();

    let handles = walk_to_directory(&base.join("link/inner"), &mut policy, 8).unwrap();

    let inner = File::open(base.join("real/inner")).unwrap();
    assert_eq!(identity(handles.last().unwrap()), identity(&inner));
    // The anchor and `base`, the target's own `/` and `base` again, then `real` and `inner`.
    assert_eq!(handles.len(), 2 * (1 + depth(&base)) + 2);
}

#[test]
fn the_policy_is_told_when_the_link_is_the_last_component() {
    let scratch = Scratch::new("walk-last");
    let base = scratch.base();
    std::fs::create_dir(base.join("real")).unwrap();
    symlink("real", base.join("link")).unwrap();
    let mut policy = Recording::default();

    let handles = walk_to_directory(&base.join("link"), &mut policy, 8).unwrap();

    assert_eq!(policy.before, [(OsString::from("link"), true)]);
    let real = File::open(base.join("real")).unwrap();
    assert_eq!(identity(handles.last().unwrap()), identity(&real));
}

#[cfg(any(target_vendor = "apple", target_os = "linux"))]
#[test]
fn directory_walk_can_write_and_read_below_a_search_only_ancestor() {
    use khive_fs::fd_relative::{open_at, open_file_at, Create, OpenFileOptions};
    use std::ffi::OsStr;
    use std::io::{Read, Write};
    use std::os::fd::AsFd;

    // SAFETY: geteuid has no arguments and only reads the effective user ID.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let scratch = Scratch::new("walk-search-only");
    let passage = scratch.base().join("passage");
    let segment = passage.join("segment");
    std::fs::create_dir_all(&segment).unwrap();
    std::fs::set_permissions(&passage, std::fs::Permissions::from_mode(0o111)).unwrap();
    let direct = File::open(&passage);
    let final_dir = walk_to_directory(&passage, &mut Refusing, 0);
    let walked = walk_to_directory(&segment, &mut Refusing, 0);
    std::fs::set_permissions(&passage, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(direct.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(
        final_dir.unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    let dirs = walked.expect("only the final directory needs listing permission");
    let segment_dir = dirs.last().unwrap();
    let name = OsStr::new("segment.bin");
    open_file_at(
        segment_dir.as_fd(),
        name,
        OpenFileOptions {
            read_write: false,
            create: Create::Exclusive,
            nonblock: false,
            mode: 0o600,
        },
    )
    .unwrap()
    .write_all(b"segment contents")
    .unwrap();
    let mut recovered = Vec::new();
    open_at(segment_dir, name, false)
        .unwrap()
        .read_to_end(&mut recovered)
        .unwrap();
    assert_eq!(recovered, b"segment contents");
}

#[test]
fn a_terminal_link_to_dot_keeps_the_directory_as_the_destination() {
    let scratch = Scratch::new("walk-link-dot");
    let base = scratch.base();
    symlink(".", base.join("link")).unwrap();
    let mut policy = Recording::default();
    let handles = walk_to_directory(&base.join("link"), &mut policy, 8).unwrap();
    assert_eq!(
        identity(handles.last().unwrap()),
        identity(&File::open(base).unwrap())
    );
    assert_eq!(policy.before, [(OsString::from("link"), true)]);
}

#[test]
fn a_refusing_policy_error_is_returned_unchanged() {
    let scratch = Scratch::new("walk-refused");
    let base = scratch.base();
    std::fs::create_dir(base.join("real")).unwrap();
    symlink("real", base.join("link")).unwrap();

    let error = walk_to_directory(&base.join("link"), &mut Refusing, 8).unwrap_err();

    assert_eq!(error.to_string(), "refused by test policy");
}

#[test]
fn a_symlink_cycle_ends_with_the_budget_error() {
    let scratch = Scratch::new("walk-cycle");
    let base = scratch.base();
    symlink("b", base.join("a")).unwrap();
    symlink("a", base.join("b")).unwrap();
    let mut policy = Counting::default();

    let error = walk_to_directory(&base.join("a/x"), &mut policy, 8).unwrap_err();

    let exhausted = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<BudgetExhausted>())
        .expect("the walk ends with the budget error");
    // The links alternate `a`, `b`, so the ninth one met is `a`.
    assert_eq!(exhausted.component, OsString::from("a"));
    assert_eq!(policy.read, 8);
}

fn policy_parent(path: &Path) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("/bin/chmod")
            .arg("-N")
            .arg(path)
            .output()
            .expect("remove private fixture ACL");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn refusal(error: &io::Error) -> &AncestorLinkRefusal {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref())
        .expect("typed shared policy refusal")
}

#[test]
fn standard_policy_hot_cold_walks_and_unsafe_parent_must_deny() {
    let scratch = Scratch::new("policy-hot-cold");
    let base = scratch.base();
    policy_parent(&base);
    std::fs::create_dir_all(base.join("real/inner")).unwrap();
    symlink("real", base.join("link")).unwrap();
    let path = base.join("link/inner");
    let mut policy = AncestorLinkPolicy::new(AncestorWalkEndpoint::FinalTarget);
    let handles = walk_to_directory(&path, &mut policy, ANCESTOR_LINK_BUDGET).unwrap();
    assert_eq!(
        identity(handles.last().unwrap()),
        identity(&File::open(base.join("real/inner")).unwrap())
    );
    println!("ancestor-policy actual walk trusted-current-user: ALLOW");

    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o777)).unwrap();
    let mut policy = AncestorLinkPolicy::new(AncestorWalkEndpoint::FinalTarget);
    let error = walk_to_directory(&path, &mut policy, ANCESTOR_LINK_BUDGET).unwrap_err();
    assert_eq!(
        refusal(&error).condition,
        AncestorLinkCondition::ParentPermissions
    );
    assert_eq!(refusal(&error).component, OsString::from("link"));
    assert_eq!(refusal(&error).parent_mode.unwrap() & 0o7777, 0o777);
    println!("ancestor-policy actual walk unsafe-parent: DENY parent_permissions");
}

fn policy_link_chain(base: &Path, count: u32) -> PathBuf {
    std::fs::create_dir_all(base.join("real/inner")).unwrap();
    policy_parent(base);
    for index in 1..=count {
        let target = if index == count {
            String::from("real")
        } else {
            format!("link{}", index + 1)
        };
        symlink(target, base.join(format!("link{index}"))).unwrap();
    }
    base.join("link1/inner")
}

#[test]
fn standard_policy_accepts_eight_links_and_refuses_nine() {
    let scratch = Scratch::new("policy-budget");
    let base = scratch.base();
    let eight = policy_link_chain(&base.join("eight"), 8);
    let nine = policy_link_chain(&base.join("nine"), 9);
    let mut policy = AncestorLinkPolicy::new(AncestorWalkEndpoint::FinalTarget);
    let handles = walk_to_directory(&eight, &mut policy, ANCESTOR_LINK_BUDGET).unwrap();
    assert_eq!(
        identity(handles.last().unwrap()),
        identity(&File::open(base.join("eight/real/inner")).unwrap())
    );
    let mut policy = AncestorLinkPolicy::new(AncestorWalkEndpoint::FinalTarget);
    let error = walk_to_directory(&nine, &mut policy, ANCESTOR_LINK_BUDGET).unwrap_err();
    assert!(error.get_ref().unwrap().is::<BudgetExhausted>());
    println!("ancestor-policy actual walk eight: ALLOW; nine: DENY budget");
}

#[test]
fn standard_policy_distinguishes_final_target_from_target_parent() {
    let scratch = Scratch::new("policy-endpoint");
    let base = scratch.base();
    policy_parent(&base);
    std::fs::create_dir(base.join("real")).unwrap();
    symlink("real", base.join("link")).unwrap();
    let mut policy = AncestorLinkPolicy::new(AncestorWalkEndpoint::FinalTarget);
    let error =
        walk_to_directory(&base.join("link"), &mut policy, ANCESTOR_LINK_BUDGET).unwrap_err();
    assert_eq!(
        refusal(&error).condition,
        AncestorLinkCondition::FinalComponent
    );
    let mut policy = AncestorLinkPolicy::new(AncestorWalkEndpoint::TargetParent);
    let handles = walk_to_directory(&base.join("link"), &mut policy, ANCESTOR_LINK_BUDGET).unwrap();
    assert_eq!(
        identity(handles.last().unwrap()),
        identity(&File::open(base.join("real")).unwrap())
    );
}

struct ReplaceAfterRead {
    policy: AncestorLinkPolicy,
    replacement: PathBuf,
    link: PathBuf,
}

impl LinkPolicy for ReplaceAfterRead {
    fn before_follow(&mut self, ctx: &LinkContext<'_>) -> io::Result<()> {
        self.policy.before_follow(ctx)
    }

    fn after_read(&mut self, ctx: &LinkContext<'_>) -> io::Result<()> {
        std::fs::rename(&self.replacement, &self.link).unwrap();
        self.policy.after_read(ctx)
    }
}

#[test]
fn standard_policy_recheck_refuses_replacement_between_hooks() {
    let scratch = Scratch::new("policy-recheck");
    let base = scratch.base();
    policy_parent(&base);
    std::fs::create_dir_all(base.join("first/inner")).unwrap();
    std::fs::create_dir_all(base.join("second/inner")).unwrap();
    symlink("first", base.join("link")).unwrap();
    symlink("second", base.join("replacement")).unwrap();
    let path = base.join("link/inner");
    let mut policy = AncestorLinkPolicy::new(AncestorWalkEndpoint::FinalTarget);
    walk_to_directory(&path, &mut policy, ANCESTOR_LINK_BUDGET).unwrap();
    let mut policy = ReplaceAfterRead {
        policy: AncestorLinkPolicy::new(AncestorWalkEndpoint::FinalTarget),
        replacement: base.join("replacement"),
        link: base.join("link"),
    };
    let error = walk_to_directory(&path, &mut policy, ANCESTOR_LINK_BUDGET).unwrap_err();
    assert_eq!(
        refusal(&error).condition,
        AncestorLinkCondition::LinkChanged
    );
    println!("ancestor-policy actual walk replacement: DENY link_changed");
}

#[cfg(target_os = "macos")]
#[test]
fn standard_policy_macos_acl_hot_cold_walks_keep_mode_bits() {
    use std::os::unix::fs::MetadataExt as _;
    let scratch = Scratch::new("policy-mac-acl");
    let base = scratch.base();
    policy_parent(&base);
    std::fs::create_dir_all(base.join("real/inner")).unwrap();
    symlink("real", base.join("link")).unwrap();
    let before_mode = std::fs::metadata(&base).unwrap().mode();
    let path = base.join("link/inner");
    let mut policy = AncestorLinkPolicy::new(AncestorWalkEndpoint::FinalTarget);
    walk_to_directory(&path, &mut policy, ANCESTOR_LINK_BUDGET).expect("no ACL grants");

    let output = std::process::Command::new("/bin/chmod")
        .args(["+a", "everyone deny add_file,delete_child"])
        .arg(&base)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::metadata(&base).unwrap().mode(), before_mode);
    let mut policy = AncestorLinkPolicy::new(AncestorWalkEndpoint::FinalTarget);
    walk_to_directory(&path, &mut policy, ANCESTOR_LINK_BUDGET)
        .expect("deny-only ACL grants nothing");

    let output = std::process::Command::new("/bin/chmod")
        .arg("-N")
        .arg(&base)
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = std::process::Command::new("/bin/chmod")
        .args(["+a", "everyone allow add_file,delete_child"])
        .arg(&base)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::metadata(&base).unwrap().mode(), before_mode);
    let mut policy = AncestorLinkPolicy::new(AncestorWalkEndpoint::FinalTarget);
    let error = walk_to_directory(&path, &mut policy, ANCESTOR_LINK_BUDGET).unwrap_err();
    assert_eq!(
        refusal(&error).condition,
        AncestorLinkCondition::ParentAclGrant
    );
    println!("ancestor-policy actual macOS ACL no/deny-only: ALLOW; grant: DENY parent_acl_grant");
}

#[test]
fn bounded_link_reads_preserve_bytes_at_zero_growth_and_exact_caps() {
    use khive_fs::directory_walk::{read_link_at, read_link_at_bounded, BoundedLinkRead};
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStringExt;

    let scratch = Scratch::new("bounded-link-bytes");
    let base = scratch.base();
    let mut target = vec![b'a'; 257];
    target[128] = 0xff;
    symlink(OsString::from_vec(target.clone()), base.join("link")).unwrap();
    let parent = File::open(&base).unwrap();
    let name = OsStr::new("link");
    for (cap, observed) in [(0, 1), (127, 128), (255, 256), (256, 257)] {
        assert_eq!(
            read_link_at_bounded(&parent, name, cap).unwrap(),
            BoundedLinkRead::TooLarge {
                observed_at_least: observed
            },
            "cap {cap}"
        );
    }
    for cap in [257, u64::MAX] {
        assert_eq!(
            read_link_at_bounded(&parent, name, cap).unwrap(),
            BoundedLinkRead::Complete(target.clone()),
            "cap {cap}"
        );
    }
    assert_eq!(
        read_link_at(&parent, name)
            .unwrap()
            .into_os_string()
            .into_vec(),
        target
    );
}

#[test]
fn bounded_link_reads_keep_native_errors_and_reject_path_names() {
    use khive_fs::directory_walk::read_link_at_bounded;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let scratch = Scratch::new("bounded-link-errors");
    let base = scratch.base();
    std::fs::write(base.join("regular"), b"data").unwrap();
    let parent = File::open(&base).unwrap();
    let regular = read_link_at_bounded(&parent, OsStr::new("regular"), 8).unwrap_err();
    assert_eq!(regular.raw_os_error(), Some(libc::EINVAL));
    let missing = read_link_at_bounded(&parent, OsStr::new("missing"), 8).unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    for name in [b"".as_slice(), b"a/b", b"/absolute", b"a\0b"] {
        let error = read_link_at_bounded(&parent, OsStr::from_bytes(name), 8).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.raw_os_error(), None);
    }
}
