//! The repository half of `git.merge` (ADR-182 Amendment 27): the merge of a branch head and a
//! published base, computed in the object store by `merge-tree --write-tree`, with no working
//! tree, no index and no hook involved.
//!
//! What the merge honours, so its result is a function of the two commits and the repository's
//! own config and nothing else:
//!
//! - Attributes come from the branch head's tree (`--attr-source=<expected_head>`), as a
//!   `git merge` on a checkout of the branch reads them, together with the repository's
//!   `info/attributes`. The clone's working tree is never consulted, and system and global
//!   attribute files are not read (`git_env`).
//! - The built-in merge drivers `text`, `binary` and `union` apply as git applies them. A driver
//!   the repository's config defines (`merge.<name>.driver`) is a program, so it never runs: each
//!   one is replaced with a program that fails, which git records as a conflict on every path
//!   whose `merge` attribute names it.
//! - Rename detection follows the repository's own config (`merge.renames`,
//!   `merge.directoryRenames`, `merge.renameLimit`), with git's defaults where it sets none.
//!   System and global config are not read.

use std::path::Path;

use serde::Serialize;

use super::{
    base_command, blocking, filter_overrides, git_command_with_overrides, run_git,
    run_git_command_output, validate_oid, LocalGitError, Result,
};

/// The command a repository-defined merge driver is replaced with. A driver is a command line the
/// repository names and git runs for each path whose `merge` attribute names it, so running it
/// would execute the repository's code. A driver that exits non-zero leaves its path conflicted,
/// and the caller then sees that path instead of a merge made by a program it never saw.
const DRIVER_NEUTRALIZED: &str = "/usr/bin/false";

/// One conflicted path, as git reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct MergeConflict {
    pub path: String,
    /// The conflict kind: git's stable message type for the path (`contents`, `binary`,
    /// `modify/delete`, `rename/delete`, `file/directory` and the others `merge-tree` names),
    /// with `contents` on a path neither side had before reported as `add/add`. A path no message
    /// names is classified from the stages git left for it.
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MergeOutcome {
    /// The git object id of the merged tree.
    Clean(String),
    /// Every conflicted path, in git's order, never a prefix.
    Conflicted(Vec<MergeConflict>),
}

fn unparsed() -> LocalGitError {
    LocalGitError::new("git_failed", "merge-tree output did not parse")
}

/// `-c` settings replacing every merge driver the repository's config defines.
fn driver_overrides(program: &Path, repo: &Path) -> Result<Vec<String>> {
    let mut command = base_command(program);
    command.arg("-C").arg(repo).args([
        "config",
        "-z",
        "--get-regexp",
        "--name-only",
        r"^merge\..+\.driver$",
    ]);
    // Exit 1 is git's answer for a pattern that matches no key.
    let output = run_git_command_output(command, &["config"], None, false, Some(1))
        .map_err(|_| LocalGitError::new("git_config", "could not enumerate merge drivers"))?;
    if output.exit_code == 1 {
        return Ok(Vec::new());
    }
    let mut drivers: Vec<String> = Vec::new();
    for key in output.stdout.split(|byte| *byte == 0) {
        if key.is_empty() {
            continue;
        }
        let key = std::str::from_utf8(key)
            .map_err(|_| LocalGitError::new("git_config", "a merge driver name is not UTF-8"))?;
        // `merge.<driver>.driver`; a driver name is a config subsection and may hold dots.
        let Some(driver) = key
            .strip_prefix("merge.")
            .and_then(|rest| rest.strip_suffix(".driver"))
            .filter(|driver| !driver.is_empty())
        else {
            continue;
        };
        // `-c` splits its argument at the first `=`, so a name holding one could not be
        // overridden, and its driver would run. Refuse rather than merge.
        if driver.contains('=') || driver.contains('\n') {
            return Err(LocalGitError::new(
                "git_config",
                "the repository defines a merge driver whose name cannot be overridden",
            ));
        }
        if !drivers.iter().any(|seen| seen == driver) {
            drivers.push(driver.to_owned());
        }
    }
    Ok(drivers
        .into_iter()
        .map(|driver| format!("merge.{driver}.driver={DRIVER_NEUTRALIZED}"))
        .collect())
}

/// The program's version, and the first capability the merge needs that it lacks.
fn merge_support_sync(
    program: &Path,
    repo: &Path,
    attr_source: &str,
) -> Result<(String, Option<&'static str>)> {
    validate_oid(attr_source, "expected_head")?;
    let version = run_git(program, repo, &["--version"], None, None, false)?;
    let version = String::from_utf8(version)
        .map_err(|_| LocalGitError::new("git_output", "invalid Git version"))?
        .trim()
        .to_owned();
    let help = run_git_command_output(
        git_command_with_overrides(program, repo, &["merge-tree", "-h"], None, &[]),
        &["merge-tree", "-h"],
        None,
        false,
        Some(129),
    )?;
    if !String::from_utf8_lossy(&help.stdout).contains("--write-tree") {
        return Ok((version, Some("merge-tree --write-tree")));
    }
    // A program that does not know the option exits 129 naming it; one that does reads the tree
    // only when an attribute is looked up, which `version` never does.
    let attr_source = format!("--attr-source={attr_source}");
    let probe = run_git_command_output(
        git_command_with_overrides(program, repo, &[&attr_source, "version"], None, &[]),
        &["version"],
        None,
        false,
        Some(129),
    )?;
    if probe.exit_code != 0 {
        return Ok((version, Some("--attr-source")));
    }
    Ok((version, None))
}

/// Asks the configured program for every option the merge uses, before anything is computed.
pub(crate) async fn merge_support(
    program: &Path,
    repo: &Path,
    attr_source: &str,
) -> Result<(String, Option<&'static str>)> {
    let program = program.to_path_buf();
    let repo = repo.to_path_buf();
    let attr_source = attr_source.to_string();
    blocking("merge-tree", false, move || {
        merge_support_sync(&program, &repo, &attr_source)
    })
    .await
}

fn merge_trees_sync(program: &Path, repo: &Path, head: &str, base: &str) -> Result<MergeOutcome> {
    validate_oid(head, "expected_head")?;
    validate_oid(base, "base")?;
    let mut overrides = filter_overrides(program, repo)?;
    overrides.extend(driver_overrides(program, repo)?);
    let attr_source = format!("--attr-source={head}");
    let argv = [
        attr_source.as_str(),
        "merge-tree",
        "--write-tree",
        "-z",
        "--messages",
        head,
        base,
    ];
    let command = git_command_with_overrides(program, repo, &argv, None, &overrides);
    // Exit 1 is a conflicted merge; any other non-zero status is refused by the runner.
    let output = run_git_command_output(command, &argv[1..], None, false, Some(1))?;
    parse_merge_tree(&output.stdout, output.exit_code == 0)
}

/// Computes the merge of `head` and `base`. Writes tree and blob objects and nothing else: no
/// ref, no index, no working file.
pub(crate) async fn merge_trees(
    program: &Path,
    repo: &Path,
    head: &str,
    base: &str,
) -> Result<MergeOutcome> {
    let program = program.to_path_buf();
    let repo = repo.to_path_buf();
    let head = head.to_string();
    let base = base.to_string();
    blocking("merge-tree", false, move || {
        merge_trees_sync(&program, &repo, &head, &base)
    })
    .await
}

/// Parses `merge-tree --write-tree -z --messages` output: the tree id, then one
/// `<mode> <oid> <stage>TAB<path>` record per conflicted stage, an empty record, then the
/// informational messages, each `<count>`, that many paths, a stable type and a free-form text.
/// Every record is NUL-terminated. Output that does not have this shape refuses `git_failed`.
pub(crate) fn parse_merge_tree(stdout: &[u8], clean: bool) -> Result<MergeOutcome> {
    // Every record ends in NUL, so the output does; without the last one, an empty record can
    // only be the one that ends the stage section.
    let body = stdout.strip_suffix(&[0]).ok_or_else(unparsed)?;
    let mut records = body.split(|byte| *byte == 0);
    let tree = records
        .next()
        .filter(|tree| crate::object_id::is_40_hex(tree))
        .ok_or_else(unparsed)?;
    let tree = String::from_utf8_lossy(tree).to_ascii_lowercase();

    let mut stages: Vec<(String, u8)> = Vec::new();
    loop {
        let record = records.next().ok_or_else(unparsed)?;
        if record.is_empty() {
            break;
        }
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or_else(unparsed)?;
        let info = std::str::from_utf8(&record[..tab]).map_err(|_| unparsed())?;
        let path = String::from_utf8_lossy(&record[tab + 1..]).into_owned();
        let mut fields = info.split(' ');
        let (Some(mode), Some(oid), Some(stage), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(unparsed());
        };
        if mode.len() != 6
            || !mode.bytes().all(|byte| byte.is_ascii_digit())
            || !crate::object_id::is_40_hex(oid.as_bytes())
            || path.is_empty()
        {
            return Err(unparsed());
        }
        let stage = match stage {
            "1" => 1,
            "2" => 2,
            "3" => 3,
            _ => return Err(unparsed()),
        };
        stages.push((path, stage));
    }

    // The first conflict message that names a path gives that path its type.
    let mut typed: Vec<(String, String)> = Vec::new();
    while let Some(count) = records.next() {
        if count.is_empty() {
            return Err(unparsed());
        }
        let count: usize = std::str::from_utf8(count)
            .ok()
            .and_then(|count| count.parse().ok())
            .ok_or_else(unparsed)?;
        let mut paths = Vec::new();
        for _ in 0..count {
            let path = records.next().ok_or_else(unparsed)?;
            paths.push(String::from_utf8_lossy(path).into_owned());
        }
        let kind = records.next().ok_or_else(unparsed)?;
        records.next().ok_or_else(unparsed)?;
        let Some(kind) = kind
            .strip_prefix(b"CONFLICT (")
            .and_then(|kind| kind.strip_suffix(b")"))
        else {
            continue;
        };
        let kind = String::from_utf8_lossy(kind).into_owned();
        for path in paths {
            if !typed.iter().any(|(seen, _)| *seen == path) {
                typed.push((path, kind.clone()));
            }
        }
    }

    if clean {
        // A clean exit that still names a conflict is not an answer to act on.
        if !stages.is_empty() || !typed.is_empty() {
            return Err(unparsed());
        }
        return Ok(MergeOutcome::Clean(tree));
    }

    let mut paths: Vec<&str> = Vec::new();
    for path in stages
        .iter()
        .map(|(path, _)| path.as_str())
        .chain(typed.iter().map(|(path, _)| path.as_str()))
    {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        return Err(unparsed());
    }
    let conflicts = paths
        .into_iter()
        .map(|path| {
            let has = |wanted: u8| {
                stages
                    .iter()
                    .any(|(seen, stage)| seen == path && *stage == wanted)
            };
            let added_on_both = !has(1) && has(2) && has(3);
            let kind = match typed.iter().find(|(seen, _)| seen == path) {
                Some((_, kind)) if kind == "contents" && added_on_both => "add/add".to_owned(),
                Some((_, kind)) => kind.clone(),
                None => match (has(1), has(2), has(3)) {
                    (true, true, true) => "contents",
                    (false, true, true) => "add/add",
                    (true, true, false) | (true, false, true) => "modify/delete",
                    _ => "unknown",
                }
                .to_owned(),
            };
            MergeConflict {
                path: path.to_owned(),
                kind,
            }
        })
        .collect();
    Ok(MergeOutcome::Conflicted(conflicts))
}

#[cfg(test)]
#[path = "local_git_merge_tests.rs"]
mod tests;
