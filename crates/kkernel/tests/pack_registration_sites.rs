//! Every place outside the kkernel tests where a linked pack must be registered, read in one test.
//!
//! A new pack touches more files than any one guard names, and those guards live in different
//! crates, scripts and CI jobs, so a missing row tends to surface one hosted run at a time. This
//! test reads each of these sites for every pack this binary links and fails once, naming every
//! missing row:
//!
//! - `crates/Cargo.toml`: the crate is a workspace member;
//! - `CLAUDE.md`: the directory map has a row for `crates/<crate>`;
//! - `crates/kkernel/policy/code-audit-khive.toml`: `[crate_ranks]` ranks the crate;
//! - `scripts/publish.sh`: the crate is in the `CRATES` publish order;
//! - `crates/khive-runtime` (`CLASSIFIED_OPERATIONS`): every handler of the pack is classified;
//! - `crates/khive-gate/docs/api/operation-access.md`: every handler has a table row.
//!
//! The kkernel tests that pin which packs this binary links by name (`gate_operation_census`,
//! `optional_pack_features`, `pack_schema_scope`, `declared_read_verbs` and
//! `descriptions_are_written_for_callers`) are further sites; they run in the same
//! `cargo test -p kkernel` as this one and each names the pack it misses.

use std::collections::BTreeSet;

use khive_runtime::pack::{PackRegistry, VerbRegistryBuilder};
use khive_runtime::{classify_operation, KhiveRuntime, RuntimeConfig};
// Keep kkernel's production force-link anchors, including feature-gated packs.
use kkernel as _;

const WORKSPACE_MANIFEST: &str = include_str!("../../Cargo.toml");
const GUIDE: &str = include_str!("../../../CLAUDE.md");
const RANK_POLICY: &str = include_str!("../policy/code-audit-khive.toml");
const PUBLISH_SCRIPT: &str = include_str!("../../../scripts/publish.sh");
const ACCESS_TABLE: &str = include_str!("../../khive-gate/docs/api/operation-access.md");

fn workspace_members() -> BTreeSet<String> {
    let manifest: toml::Table = toml::from_str(WORKSPACE_MANIFEST).expect("workspace manifest");
    manifest["workspace"]["members"]
        .as_array()
        .expect("workspace members are a list")
        .iter()
        .map(|member| member.as_str().expect("a member is a string").to_owned())
        .collect()
}

fn ranked_crates() -> BTreeSet<String> {
    let policy: toml::Table = toml::from_str(RANK_POLICY).expect("code-audit policy");
    policy["crate_ranks"]
        .as_table()
        .expect("the policy declares a crate_ranks table")
        .keys()
        .cloned()
        .collect()
}

/// The crates of the `CRATES=( ... )` list, in any order, comments dropped.
fn published_crates() -> BTreeSet<String> {
    let body = PUBLISH_SCRIPT
        .split_once("\nCRATES=(\n")
        .expect("publish.sh declares CRATES=(")
        .1;
    let body = body
        .split_once("\n)\n")
        .expect("publish.sh closes the CRATES list")
        .0;
    body.lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|token| !token.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

fn guide_has_map_row(crate_name: &str) -> bool {
    let row = format!("| `crates/{crate_name}`");
    GUIDE
        .lines()
        .any(|line| line.trim_start().starts_with(&row))
}

fn access_table_has_row(verb: &str) -> bool {
    let row = format!("| `{verb}` ");
    ACCESS_TABLE
        .lines()
        .any(|line| line.trim_start().starts_with(&row))
}

#[test]
fn every_linked_pack_is_registered_at_every_site() {
    let packs: Vec<String> = PackRegistry::discovered_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert!(
        packs.iter().any(|pack| pack == "kg"),
        "the linked population must include kg: {packs:?}"
    );
    let members = workspace_members();
    let ranked = ranked_crates();
    let published = published_crates();
    for (site, crates) in [
        ("workspace members", &members),
        ("crate_ranks", &ranked),
        ("publish order", &published),
    ] {
        assert!(
            crates.contains("khive-pack-kg"),
            "the {site} reader found no khive-pack-kg, so it reads nothing: {crates:?}"
        );
    }
    assert!(
        guide_has_map_row("khive-pack-kg"),
        "the directory map reader found no kg row"
    );
    assert!(
        access_table_has_row("stats"),
        "the access table reader found no stats row"
    );

    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: packs.clone(),
        actor_id: None,
        brain_profile: None,
        ..RuntimeConfig::no_embeddings()
    })
    .expect("in-memory metadata runtime");
    let mut builder = VerbRegistryBuilder::new();
    PackRegistry::register_packs(&packs, runtime, &mut builder)
        .expect("register every linked pack");
    let registry = builder.build_metadata().expect("complete handler metadata");
    let handlers = registry.all_handlers_with_names();
    // A pack's verbs are read below by the handlers whose owner is its name;
    // an owner spelled otherwise would leave that pack with nothing to check.
    let unowned: Vec<String> = handlers
        .iter()
        .filter(|(owner, _)| !packs.iter().any(|pack| pack.as_str() == *owner))
        .map(|(owner, handler)| format!("{owner} {}", handler.name))
        .collect();
    assert!(
        unowned.is_empty(),
        "handlers whose owner is no linked pack, so no check reads them: {unowned:?}"
    );
    assert!(
        handlers.iter().any(|(owner, _)| *owner == "kg"),
        "kg owns no handler, so the owner reader reads nothing"
    );

    let mut missing = Vec::new();
    for pack in &packs {
        let crate_name = format!("khive-pack-{pack}");
        if !members.contains(&crate_name) {
            missing.push(format!(
                "{pack}: crates/Cargo.toml has no workspace member {crate_name}"
            ));
        }
        if !guide_has_map_row(&crate_name) {
            missing.push(format!(
                "{pack}: CLAUDE.md has no directory map row for crates/{crate_name}"
            ));
        }
        if !ranked.contains(&crate_name) {
            missing.push(format!(
                "{pack}: crates/kkernel/policy/code-audit-khive.toml [crate_ranks] has no {crate_name}"
            ));
        }
        if !published.contains(&crate_name) {
            missing.push(format!(
                "{pack}: scripts/publish.sh CRATES has no {crate_name}"
            ));
        }
        let pack_handlers: Vec<&str> = handlers
            .iter()
            .filter(|(owner, _)| *owner == pack.as_str())
            .map(|(_, handler)| handler.name)
            .collect();
        for verb in pack_handlers {
            if classify_operation(verb).is_none() {
                missing.push(format!(
                    "{pack}: {verb} is not in CLASSIFIED_OPERATIONS (khive-runtime operation classifier)"
                ));
            }
            if !access_table_has_row(verb) {
                missing.push(format!(
                    "{pack}: crates/khive-gate/docs/api/operation-access.md has no row for {verb}"
                ));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "{} registration rows are missing:\n{}",
        missing.len(),
        missing.join("\n")
    );
}
