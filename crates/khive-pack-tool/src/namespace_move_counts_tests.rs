//! The namespace move counts the authorization rows it leaves behind with its own
//! restatement of this pack's liveness, grant-state and expiry tests.
//!
//! `khive-db` cannot depend on this crate, so this is the test in a crate that
//! sees both: it writes rows with the pack's own writers, asks the pack's own
//! readers which of them are in force, and requires the move's two counts to
//! agree with those answers.

use khive_db::namespace_move::{move_namespace, MoveRequest, MoveRoute, SubjectClass};
use khive_pack_kg::KgPack;
use khive_runtime::{KhiveRuntime, Namespace, NamespaceToken, VerbRegistryBuilder};
use serde_json::json;

use crate::handlers;
use crate::policy::{
    delete_policy, insert_grant_request, select_active_grant, select_deciding_policy,
    set_grant_status, spend_grant_use, upsert_policy, GrantRow, GrantSpend, PolicyWrite,
};
use crate::ToolPack;

const ADMIN: &str = "operator";

async fn request_grant(runtime: &KhiveRuntime, actor: &str, tool: &str) -> GrantRow {
    insert_grant_request(runtime, "source", actor, tool, None, None, None)
        .await
        .expect("grant requested")
}

async fn decide(runtime: &KhiveRuntime, token: &NamespaceToken, row: &GrantRow, status: &str) {
    set_grant_status(runtime, token, row, status, ADMIN, None, None, None)
        .await
        .expect("grant decided");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn khive_db_counts_match_the_tool_packs_own_liveness_and_expiry_reads() {
    let runtime = KhiveRuntime::memory().expect("memory runtime");
    let token = runtime
        .authorize(Namespace::parse("source").expect("test namespace"))
        .expect("namespace token");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    builder.register(ToolPack::new(runtime.clone()));
    let registry = builder.build().expect("registry builds");
    registry.apply_schema_plans(runtime.backend());
    runtime.install_edge_rules(registry.all_edge_rules());

    // Three policies in the source, one of them soft-deleted, and one live policy
    // in a neighbour namespace that no count may include.
    for (ns, tool, decision) in [
        ("source", "tool-live", "allow"),
        ("source", "tool-live-2", "allow"),
        ("source", "tool-gone", "deny"),
        ("other", "tool-other", "allow"),
    ] {
        let write = PolicyWrite {
            actor: "agent",
            tool,
            decision,
            note: None,
            replaces: None,
            author: ADMIN,
        };
        upsert_policy(&runtime, ns, write)
            .await
            .expect("policy written");
    }
    delete_policy(&runtime, "source", "agent", "tool-gone", ADMIN)
        .await
        .expect("policy soft-deleted");

    // Four granted grants that differ only in expiry: none, in the future, one
    // microsecond ago, and exactly now, which the pack's reader treats as expired.
    let now = 1_000_000_000_000_i64;
    let expiries = [None, Some(now + 60_000_000), Some(now - 1), Some(now)];
    let mut actors = Vec::new();
    for (index, expires_at) in expiries.into_iter().enumerate() {
        let actor = format!("agent-{index}");
        let row = insert_grant_request(&runtime, "source", &actor, "tool-x", None, None, None)
            .await
            .expect("grant requested");
        set_grant_status(
            &runtime, &token, &row, "granted", ADMIN, expires_at, None, None,
        )
        .await
        .expect("grant decided");
        actors.push(actor);
    }

    // Four more grants, none of them expired, that the pack does not read as in
    // force: one requested and never decided, one denied, one revoked after it was
    // granted, and one granted for a tool that was registered afterwards, which
    // the pack records as invalidated by that registration.
    request_grant(&runtime, "agent-requested", "tool-x").await;
    let denied = request_grant(&runtime, "agent-denied", "tool-x").await;
    decide(&runtime, &token, &denied, "denied").await;
    let revoked = request_grant(&runtime, "agent-revoked", "tool-x").await;
    decide(&runtime, &token, &revoked, "granted").await;
    decide(&runtime, &token, &revoked, "revoked").await;
    let invalidated = request_grant(&runtime, "agent-invalidated", "tool-new").await;
    decide(&runtime, &token, &invalidated, "granted").await;
    // And a counted grant whose one use the pack's own spend unit consumed.
    let spent = request_grant(&runtime, "agent-spent", "tool-x").await;
    set_grant_status(
        &runtime,
        &token,
        &spent,
        "granted",
        ADMIN,
        None,
        Some(1),
        None,
    )
    .await
    .expect("counted grant decided");
    assert_eq!(
        spend_grant_use(
            &runtime,
            "source",
            &spent.id,
            "agent-spent",
            "tool-x",
            None,
            None
        )
        .await
        .expect("spend unit"),
        GrantSpend::Consumed { uses_left: 0 }
    );
    handlers::register(&runtime, &token, json!({"name": "tool-new"}))
        .await
        .expect("tool registered");

    // What the pack itself says is in force.
    let mut live_policies = 0_u64;
    for tool in ["tool-live", "tool-live-2", "tool-gone"] {
        let decided = select_deciding_policy(&runtime, "source", "agent", tool)
            .await
            .expect("policy read");
        live_policies += u64::from(decided.is_some());
    }
    let mut grants_in_force = 0_u64;
    for actor in &actors {
        let active = select_active_grant(&runtime, "source", actor, "tool-x", now, None, None)
            .await
            .expect("grant read");
        grants_in_force += u64::from(active.is_some());
    }
    let mut extra_in_force = 0_u64;
    for (actor, tool) in [
        ("agent-requested", "tool-x"),
        ("agent-denied", "tool-x"),
        ("agent-revoked", "tool-x"),
        ("agent-invalidated", "tool-new"),
        ("agent-spent", "tool-x"),
    ] {
        let active = select_active_grant(&runtime, "source", actor, tool, now, None, None)
            .await
            .expect("grant read");
        extra_in_force += u64::from(active.is_some());
    }
    assert_eq!(live_policies, 2, "soft-deleted policy is not in force");
    assert_eq!(grants_in_force, 2, "an expired grant is not in force");
    assert_eq!(extra_in_force, 0, "none of the five is in force");

    // The registered tool is the one subject in the source, so it is the one class
    // routed. The authorization rows stay whatever is routed.
    let request = MoveRequest::new(
        "source",
        vec![MoveRoute {
            class: SubjectClass::Entity("project".to_string()),
            target: "elsewhere".to_string(),
        }],
    )
    .at(now);
    let writer = runtime.backend().pool().writer().expect("writer");
    let counts = writer
        .transaction(|conn| {
            move_namespace(conn, &request).map_err(|error| match error {
                khive_db::namespace_move::MoveError::Sqlite(error) => error.into(),
                error => khive_db::SqliteError::InvalidData(error.to_string()),
            })
        })
        .expect("the registered tool moves");

    assert_eq!(counts.left_behind.get("tool_policy"), Some(&3));
    assert_eq!(counts.left_behind.get("tool_grants"), Some(&9));
    assert_eq!(counts.live_policies_left_behind, live_policies);
    assert_eq!(counts.grants_in_force_left_behind, grants_in_force);
}
