//! End-to-end tests for `BrainPack` as a `DispatchHook`.
//!
//! Per ADR-032, `BrainState` now holds a profile registry; the BalancedRecall
//! profile's `total_events` counter lives in `snapshot.balanced_recall.total_events`.
//! These tests verify the dispatch hook still updates the balanced-recall state.

#[path = "../../khive-runtime/tests/support/receipt_credentials.rs"]
mod receipt_credentials;

use std::sync::Arc;

use khive_pack_brain::BrainPack;
use khive_pack_kg::KgPack;
use khive_pack_memory::MemoryPack;
use khive_runtime::{
    DispatchHook, KhiveRuntime, Namespace, PackRuntime, VerbRegistry, VerbRegistryBuilder,
};
use serde_json::json;

/// Promote `namespace` on `brain` via the production dispatch path.
///
/// Calls `brain.dispatch("brain.profiles", …)` which acquires the dispatch
/// gate and runs the full `ensure_loaded` path (snapshot + event-replay +
/// pending-signals drain).  The `_registry` passed here needs no brain
/// registration because the brain verb is routed entirely within the
/// `BrainPack::dispatch` impl.
async fn promote_namespace(brain: &BrainPack, rt: &KhiveRuntime, namespace: &str) {
    use khive_runtime::{Namespace, VerbRegistryBuilder};
    let registry = VerbRegistryBuilder::new()
        .build()
        .expect("minimal registry for promotion");
    let ns = Namespace::parse(namespace).expect("valid namespace string");
    let token = rt.authorize(ns).expect("authorize namespace token");
    brain
        .dispatch("brain.profiles", json!({}), &registry, &token)
        .await
        .expect("brain.profiles must succeed to promote namespace via production path");
}

/// A successful, empty recall is a real useful hook signal (`RecallMiss`).
/// KG `create` is intentionally `Irrelevant` to the brain interpreter.
async fn dispatch_recall_miss(registry: &VerbRegistry, query: &str) {
    let hits = registry
        .dispatch("memory.recall", json!({ "query": query, "limit": 1 }))
        .await
        .expect("empty memory.recall must succeed");
    assert_eq!(
        hits.as_array().map(Vec::len),
        Some(0),
        "expected no recall hits"
    );
}

/// Cold-path regression: the hook must update brain state even when no namespace
/// has been pre-activated.  Before the fix, `on_dispatch` returned early whenever
/// `active_namespace != event.namespace`, silently dropping the first (and all
/// subsequent) cold-namespace events.
///
/// This test passes NO prior activation call.
/// The registry's default namespace is "local"; the hook must create a cold bucket
/// for "local" and apply the signal there.
///
/// Additionally: after firing the hook signal, the namespace is promoted
/// via the production `brain.dispatch("brain.profiles", …)` path.
/// The signal must survive into the active state.
#[tokio::test]
async fn dispatch_hook_fires_on_cold_namespace_no_prior_activation() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let brain = Arc::new(BrainPack::new(rt.clone()));
    // Deliberately do NOT activate any namespace — this is the cold path.

    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(MemoryPack::new(
        receipt_credentials::with_receipt_credentials(rt.clone()),
    ));
    let hook: Arc<dyn DispatchHook> = brain.clone();
    builder.with_dispatch_hook(hook);
    let registry = builder.build().expect("registry builds");

    // Fire a real useful verb with the default "local" namespace.
    dispatch_recall_miss(&registry, "cold hook no matching memory").await;

    // Promote via the production dispatch path (acquires gate, runs ensure_loaded,
    // drains the pending queue).
    promote_namespace(&brain, &rt, "local").await;

    // The active snapshot must reflect the queued signal.
    let snap = brain.snapshot();
    assert_eq!(
        snap.balanced_recall.total_events, 1,
        "active snapshot total_events must be 1 after cold-hook signal survives promotion; got {}",
        snap.balanced_recall.total_events
    );
}

/// Two-namespace regression: signals routed to different namespaces must be
/// accounted independently, and neither must bleed into the other.
///
/// Registry A dispatches with namespace "ns-alpha"; registry B dispatches with
/// "ns-beta".  After 2 + 3 dispatches the cold buckets must hold 2 and 3
/// respectively.
///
/// Additionally: after recording, both namespaces are promoted via
/// the production dispatch path and the totals must survive into each
/// respective active snapshot.
#[tokio::test]
async fn dispatch_hook_applies_signals_per_namespace_independently() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let brain = Arc::new(BrainPack::new(rt.clone()));
    // No prior activation — both namespaces are cold.

    let build_registry = |ns: &str| {
        let rt2 = rt.clone();
        let brain2 = brain.clone();
        let ns_owned = ns.to_string();
        let mut builder = VerbRegistryBuilder::new();
        builder.register(KgPack::new(rt2));
        builder.register(MemoryPack::new(
            receipt_credentials::with_receipt_credentials(rt.clone()),
        ));
        builder.with_default_namespace(ns_owned);
        let hook: Arc<dyn DispatchHook> = brain2;
        builder.with_dispatch_hook(hook);
        builder.build().expect("registry builds")
    };

    let reg_alpha = build_registry("ns-alpha");
    let reg_beta = build_registry("ns-beta");

    // 2 useful dispatches to ns-alpha.
    for i in 0..2u32 {
        dispatch_recall_miss(&reg_alpha, &format!("alpha cold hook miss {i}")).await;
    }
    // 3 useful dispatches to ns-beta.
    for i in 0..3u32 {
        dispatch_recall_miss(&reg_beta, &format!("beta cold hook miss {i}")).await;
    }

    // Promote ns-alpha via the production dispatch path.
    promote_namespace(&brain, &rt, "ns-alpha").await;

    let snap_alpha = brain.snapshot();
    assert_eq!(
        snap_alpha.balanced_recall.total_events, 2,
        "ns-alpha active snapshot must show 2 events after promotion; got {}",
        snap_alpha.balanced_recall.total_events
    );

    // Promote ns-beta via the production dispatch path.
    promote_namespace(&brain, &rt, "ns-beta").await;

    let snap_beta = brain.snapshot();
    assert_eq!(
        snap_beta.balanced_recall.total_events, 3,
        "ns-beta active snapshot must show 3 events after promotion; got {}",
        snap_beta.balanced_recall.total_events
    );
}

#[tokio::test]
async fn brain_pack_hook_does_not_fire_on_unknown_verb() {
    // Sanity: dispatch failure must not corrupt brain state. The hook only
    // fires on SUCCESSFUL dispatch — unknown verbs return an error before
    // the hook is invoked.
    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let brain = Arc::new(BrainPack::new(rt.clone()));

    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let hook: Arc<dyn DispatchHook> = brain.clone();
    builder.with_dispatch_hook(hook);
    let registry = builder.build().expect("registry builds");

    let _ = registry.dispatch("frobnicate_nonexistent", json!({})).await;

    // Promote "local" via the production path to flush any pending signals.
    // A failed dispatch must not have enqueued any signal, so total_events stays 0.
    promote_namespace(&brain, &rt, "local").await;

    let snap = brain.snapshot();
    assert_eq!(
        snap.balanced_recall.total_events, 0,
        "failed dispatch must NOT fire the hook; total_events must remain 0 after promotion; got {}",
        snap.balanced_recall.total_events
    );
}

/// Snapshot + cold hook signal regression: if a namespace has persisted history
/// from prior `brain.feedback` calls, `ensure_loaded` must restore from the
/// persisted snapshot AND then apply any queued hook signals on top.
///
/// This test exercises the TRUE DB cold path: a second `BrainPack` instance is
/// constructed over the same `KhiveRuntime` (same SQLite DB) with no in-memory
/// state.  The queued signal is enqueued while the namespace is genuinely unknown
/// to the second instance (goes to `pending_hook_signals`, not `saved_states`).
/// On first access the second instance must reload from the persisted DB snapshot
/// and drain the pending queue on top.
///
/// Sequence:
///   1. Create a real entity for brain.feedback target validation.
///   2. Using brain_a, dispatch 5 brain.feedback calls, each persisting its
///      snapshot into the shared DB. Record persisted_total == 5.
///   3. Construct brain_b = BrainPack::new(rt.clone()), a fresh instance over
///      the same runtime/DB with empty in-memory state.  brain_a is no longer
///      used; its in-memory state is not accessible to brain_b.
///   4. Fire one empty memory-recall hook signal through brain_b for "local".
///      Because brain_b has never loaded "local", route_signal enqueues it in
///      pending_hook_signals (true cold pending path).
///   5. Promote "local" in brain_b via the production dispatch path
///      (brain_b.dispatch("brain.profiles", …)).  ensure_loaded must:
///        a. load the DB snapshot (5 events)
///        b. drain the 1 pending hook signal on top
///        → total_events = 6
///   6. Assert brain_b.snapshot().balanced_recall.total_events == persisted_total + 1.
#[tokio::test]
async fn cold_hook_signal_applies_on_top_of_persisted_snapshot() {
    use khive_runtime::Namespace;

    let rt = KhiveRuntime::new(khive_runtime::RuntimeConfig {
        db_path: None,
        brain_profile: None,
        actor_id: Some("brain-feedback-test".to_string()),
        packs: vec!["kg".to_string()],
        ..khive_runtime::RuntimeConfig::no_embeddings()
    })
    .expect("in-memory runtime with attributed feedback caller");

    // --- Step 1: create a real entity for feedback target validation ---
    // A separate brain/kg registry creates the entity; the entity UUID is used
    // by brain_a for brain.feedback target validation.
    let setup_registry = {
        let mut builder = VerbRegistryBuilder::new();
        builder.register(KgPack::new(rt.clone()));
        builder.register(BrainPack::new(rt.clone()));
        builder.build().expect("setup registry")
    };
    let entity_result = setup_registry
        .dispatch(
            "create",
            json!({
                "kind": "entity",
                "name": "SnapshotProbeTarget",
                "entity_kind": "concept"
            }),
        )
        .await
        .expect("create entity for feedback target");
    let target_id = entity_result["id"]
        .as_str()
        .expect("created entity must have id")
        .to_string();

    // --- Step 2: dispatch 5 brain.feedback calls via brain_a ---
    // Every call writes the "local" namespace snapshot into the shared DB.
    let brain_a = BrainPack::new(rt.clone());
    let empty_registry = VerbRegistryBuilder::new()
        .build()
        .expect("minimal registry");
    let local_ns = Namespace::parse("local").expect("local namespace");
    let local_token = rt.authorize(local_ns).expect("local token");

    brain_a
        .dispatch("brain.profiles", json!({}), &empty_registry, &local_token)
        .await
        .expect("promote local namespace in brain_a before feedback");

    for _ in 0..5u32 {
        brain_a
            .dispatch(
                "brain.feedback",
                json!({ "target_id": target_id, "signal": "useful" }),
                &empty_registry,
                &local_token,
            )
            .await
            .expect("brain.feedback must succeed");
    }

    let persisted_total = brain_a.snapshot().balanced_recall.total_events;
    assert_eq!(
        persisted_total, 5,
        "after 5 feedback calls brain_a snapshot must show 5 total_events; got {persisted_total}"
    );

    // --- Step 3: construct brain_b — fresh instance, empty in-memory state ---
    // brain_a is dropped after this point; brain_b shares the same SQLite DB
    // via rt.clone() but starts with a completely empty PersistenceTracker and
    // BrainState.  This is the true DB cold-start scenario.
    drop(brain_a);
    let brain_b = Arc::new(BrainPack::new(rt.clone()));

    // --- Step 4: fire one useful memory hook signal through brain_b ---
    // brain_b has never seen "local"; route_signal must enqueue the signal in
    // pending_hook_signals (cold pending path, not the saved_states path).
    let mut hook_builder = VerbRegistryBuilder::new();
    hook_builder.register(KgPack::new(rt.clone()));
    hook_builder.register(MemoryPack::new(
        receipt_credentials::with_receipt_credentials(rt.clone()),
    ));
    hook_builder.with_default_namespace("local".to_string());
    let hook_arc: Arc<dyn DispatchHook> = brain_b.clone();
    hook_builder.with_dispatch_hook(hook_arc);
    let hook_registry = hook_builder.build().expect("hook registry for brain_b");

    dispatch_recall_miss(&hook_registry, "cold replay no matching memory").await;

    // --- Step 5: promote "local" in brain_b via the production dispatch path ---
    // ensure_loaded must:
    //   a. load the persisted DB snapshot (total_events = 5 from brain_a's writes)
    //   b. drain the 1 pending hook signal enqueued in step 4
    // If either sub-step is broken the final count will not equal 6.
    brain_b
        .dispatch("brain.profiles", json!({}), &empty_registry, &local_token)
        .await
        .expect("promote local namespace in brain_b via cold DB load");

    // --- Step 6: assert total = persisted (5) + cold pending signal (1) ---
    let snap = brain_b.snapshot();
    assert_eq!(
        snap.balanced_recall.total_events,
        persisted_total + 1,
        "brain_b cold-reload must yield persisted total ({persisted_total}) + \
         1 queued signal; got {}",
        snap.balanced_recall.total_events
    );
}

// ---- bfbb65d1 regression: brain.feedback target_id is namespace-agnostic ----

/// `brain.feedback` must ACCEPT a `target_id` that lives in another namespace.
///
/// ADR-007 Rule 2 / PR-A1: by-ID ops (get / update / delete / merge — and
/// feedback) resolve a globally-unique UUID with no namespace check; the Gate
/// owns authorization, not a post-fetch namespace comparison. Rule 3b recall
/// fans out actor-stamped memories from other namespaces by design (a lambda's
/// episodic memories carry its actor namespace), so a primary-only check
/// rejected the feedback loop's own recalled targets — exactly shared
/// feedback-discipline breakage this fixes.
///
/// This reverses the earlier primary-only behavior, which cited
/// ADR-007 for a rule the document does not contain (the word "feedback" never
/// appears in ADR-007; lines 213-221 are the dispatch-boundary token-minting
/// paragraph, unrelated to targeting foreign records).
#[tokio::test]
async fn brain_feedback_accepts_foreign_namespace_target_id() {
    let rt = KhiveRuntime::new(khive_runtime::RuntimeConfig {
        db_path: None,
        brain_profile: None,
        actor_id: Some("brain-feedback-test".to_string()),
        packs: vec!["kg".to_string()],
        ..khive_runtime::RuntimeConfig::no_embeddings()
    })
    .expect("in-memory runtime with attributed feedback caller");

    let ns_primary = Namespace::parse("brain-primary-ns").unwrap();
    let ns_foreign = Namespace::parse("brain-foreign-ns").unwrap();

    // A recalled note (the episodic-memory analog) stamped in the foreign
    // namespace — the Rule 3b fanout target class.
    let tok_foreign = rt.authorize(ns_foreign.clone()).unwrap();
    let foreign_note = rt
        .create_note(
            &tok_foreign,
            "observation",
            None,
            "foreign-namespace recalled memory",
            None,
            None,
            vec![],
        )
        .await
        .unwrap();
    let foreign_id = foreign_note.id.as_hyphenated().to_string();

    // Caller in a different primary namespace with NO visibility grant for the
    // foreign ns. resolve_by_id is ID-only (ignores namespace AND visible set),
    // so feedback must still resolve the foreign target. Using a bare token pins
    // the FULL ns-agnostic contract: this test fails under the old primary-only
    // `resolve_primary` AND under any future visible-set-gated `resolve`.
    let tok_primary = rt.authorize(ns_primary.clone()).unwrap();

    let brain = BrainPack::new(rt.clone());
    let empty_registry = VerbRegistryBuilder::new().build().unwrap();
    brain
        .dispatch("brain.profiles", json!({}), &empty_registry, &tok_primary)
        .await
        .expect("promote primary namespace");

    // Feedback on the foreign-namespace target now RESOLVES and emits
    // (previously returned NotFound under the primary-only check).
    let out = brain
        .dispatch(
            "brain.feedback",
            json!({ "target_id": foreign_id, "signal": "useful" }),
            &empty_registry,
            &tok_primary,
        )
        .await;
    assert!(
        out.is_ok(),
        "brain.feedback on a foreign-namespace target must succeed \
         (ADR-007 Rule 2 by-ID resolution); got: {out:?}"
    );

    // A genuinely absent UUID still returns NotFound.
    let absent = "00000000-0000-4000-8000-000000000000";
    let err = brain
        .dispatch(
            "brain.feedback",
            json!({ "target_id": absent, "signal": "useful" }),
            &empty_registry,
            &tok_primary,
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().to_lowercase().contains("not found"),
        "brain.feedback on an absent target_id must return NotFound; got: {err}"
    );
}

// ---- issue #459 regression: real memory.recall through the real VerbRegistry ----

/// #459: a genuine `memory.recall` dispatch — through the real `VerbRegistry`,
/// with `BrainPack` installed only as the post-dispatch `DispatchHook` (not
/// constructed as a hand-built bare `"recall"` event) — must move both the
/// temporal posterior and the hit entity's posterior.
///
/// Before the fix, `interpret()` in `event.rs` recognized only the bare
/// legacy verb `"recall"`. The runtime hook (`khive-runtime/src/pack.rs`
/// around line 1044) fires with `verb = "memory.recall"` (the verb it
/// actually dispatched) and attaches the first hit's id as `target_id`
/// (`:1055-1063`). `interpret` returned `Irrelevant` for the namespaced verb,
/// so `on_dispatch` applied no signal at all and real production recall
/// traffic never taught the brain anything. The old regression in
/// `src/tests.rs` masked this because it built a bare `"recall"` `Event`
/// directly instead of dispatching through a registry.
///
/// This test seeds one real memory via `memory.remember`, recalls it via
/// `memory.recall` dispatched through `VerbRegistry::dispatch` (the exact
/// namespaced verb the runtime uses), and asserts:
///   - the recall actually hit the seeded memory (sanity: proves the signal
///     path fires on a *real* hit, not a miss);
///   - `balanced_recall.temporal` moved off its `BetaPosterior::new(1.0, 9.0)`
///     prior;
///   - `balanced_recall.entity_posteriors` did not gain an entry for the hit's
///     id: a recall hit is exposure, not a judgment, so per-entity evidence is
///     untouched.
#[tokio::test]
async fn memory_recall_through_real_registry_updates_brain_posteriors() {
    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let brain = Arc::new(BrainPack::new(rt.clone()));

    // BrainPack is installed ONLY as the dispatch hook here — it is not
    // registered as a verb-serving pack in this registry. The hook fires
    // purely off the runtime's real post-dispatch machinery.
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(MemoryPack::new(
        receipt_credentials::with_receipt_credentials(rt.clone()),
    ));
    let hook: Arc<dyn DispatchHook> = brain.clone();
    builder.with_dispatch_hook(hook);
    let registry = builder.build().expect("registry builds");

    // Seed one real, recallable memory.
    let remembered = registry
        .dispatch(
            "memory.remember",
            json!({
                "content": "The attention mechanism in transformers uses Q K V matrices",
                "memory_type": "semantic",
                "salience": 0.8,
                "decay": 0.01
            }),
        )
        .await
        .expect("memory.remember succeeds");
    let note_id = remembered["id"]
        .as_str()
        .expect("remembered note has id")
        .to_string();

    // Snapshot BEFORE the real recall dispatch — baseline for the delta assertions.
    let before = brain.snapshot().balanced_recall;

    // Real memory.recall through the real registry — the exact verb
    // (`"memory.recall"`, namespaced) and entrypoint (`VerbRegistry::dispatch`,
    // not a hand-built Event) that production traffic uses.
    let recall_result = registry
        .dispatch(
            "memory.recall",
            json!({ "query": "attention mechanism transformers", "limit": 1 }),
        )
        .await
        .expect("memory.recall succeeds");

    let hits = recall_result.as_array().expect("recall returns an array");
    assert!(
        !hits.is_empty(),
        "recall must produce a real hit, not a miss"
    );
    let hit_id = hits[0]["id"].as_str().expect("hit has id").to_string();
    assert_eq!(
        hit_id, note_id,
        "recall must hit the memory just remembered (sanity check before asserting learning)"
    );

    // Promote "local" via the production dispatch path so the hook-queued
    // signal (which landed in PersistenceTracker, cold or active) is drained
    // into the live BrainState we're about to inspect.
    promote_namespace(&brain, &rt, "local").await;

    let after = brain.snapshot().balanced_recall;

    assert_ne!(
        (after.temporal.alpha(), after.temporal.beta()),
        (before.temporal.alpha(), before.temporal.beta()),
        "temporal posterior must move on a real memory.recall hit dispatched \
         through the real VerbRegistry; before={:?} after={:?}",
        (before.temporal.alpha(), before.temporal.beta()),
        (after.temporal.alpha(), after.temporal.beta())
    );

    let hit_uuid: uuid::Uuid = hit_id.parse().expect("hit id is a valid uuid");
    assert!(
        !after.entity_posteriors.contains_key(&hit_uuid),
        "a recall hit is not a judgment and must not create a per-entity posterior"
    );
    assert_eq!(
        after.entity_posteriors, before.entity_posteriors,
        "no per-entity posterior may change on a recall hit"
    );
}

#[tokio::test]
async fn projected_recall_preserves_real_brain_hook_hit_and_attribution() {
    use std::sync::Mutex;

    use khive_storage::{Event, EventView};

    struct RecordingBrain {
        brain: Arc<BrainPack>,
        recalls: Mutex<Vec<Event>>,
    }

    #[async_trait::async_trait]
    impl DispatchHook for RecordingBrain {
        async fn on_dispatch(&self, view: &EventView) {
            if view.event.verb == "memory.recall" {
                self.recalls.lock().unwrap().push(view.event.clone());
            }
            self.brain.on_dispatch(view).await;
        }
    }

    const CONTENT: &str = "recall projection witness for a cedar orchard";
    const PROFILE: &str = "balanced-recall-v1";
    let runtime = KhiveRuntime::memory().expect("in-memory runtime");
    let brain = Arc::new(BrainPack::new(runtime.clone()));
    promote_namespace(&brain, &runtime, "local").await;
    let hook = Arc::new(RecordingBrain {
        brain: brain.clone(),
        recalls: Mutex::new(Vec::new()),
    });

    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    builder.register(BrainPack::new(runtime.clone()));
    builder.register(MemoryPack::new(
        receipt_credentials::with_receipt_credentials(runtime),
    ));
    builder.with_dispatch_hook(hook.clone());
    let registry = builder.build().unwrap();
    let remembered = registry
        .dispatch(
            "memory.remember",
            json!({"content": CONTENT, "salience": 0.7}),
        )
        .await
        .unwrap();
    let note_id = remembered["id"]
        .as_str()
        .unwrap()
        .parse::<uuid::Uuid>()
        .unwrap();
    let before = brain.snapshot().balanced_recall.total_events;

    let args = json!({
        "query": CONTENT, "limit": 1, "fusion_strategy": "keyword_only",
        "min_score": 0.0, "profile_id": PROFILE,
    });
    let full = registry
        .dispatch("memory.recall", args.clone())
        .await
        .unwrap();
    assert_eq!(full[0]["id"], note_id.to_string());
    assert_eq!(full[0]["served_by_profile_id"], PROFILE);
    assert_eq!(full[0]["serve_attribution"], "profile");
    {
        let recalls = hook.recalls.lock().unwrap();
        assert_eq!(recalls.len(), 1);
        assert_eq!(recalls[0].target_id, Some(note_id));
    }

    let mut selection = args;
    selection["fields"] = json!(["content"]);
    let projected = registry
        .dispatch("memory.recall", selection.clone())
        .await
        .unwrap();
    assert_eq!(projected, json!([{"content": CONTENT}]));
    {
        let recalls = hook.recalls.lock().unwrap();
        assert_eq!(recalls.len(), 2);
        assert_eq!(
            recalls[1].target_id,
            Some(note_id),
            "projected recall must keep the real hook hit instead of reporting a miss"
        );
        assert_eq!(recalls[1].payload, recalls[0].payload);
        assert_eq!(
            recalls[1].payload,
            json!({
                "served_by_profile_id": PROFILE, "serve_attribution": "profile",
            })
        );
    }

    selection["include_timings"] = json!(true);
    let enveloped = registry
        .dispatch("memory.recall", selection.clone())
        .await
        .unwrap();
    assert_eq!(enveloped["results"], projected);
    assert!(enveloped["timings"].is_object());
    {
        let recalls = hook.recalls.lock().unwrap();
        assert_eq!(recalls.len(), 3);
        assert_eq!(recalls[2].target_id, recalls[1].target_id);
        assert_eq!(recalls[2].payload, recalls[1].payload);
    }

    selection["include_timings"] = json!(false);
    selection["query"] = json!("zebra glacier unmatchable");
    let failures_before_miss = brain.snapshot().balanced_recall.temporal.beta();
    assert_eq!(
        registry
            .dispatch("memory.recall", selection.clone())
            .await
            .unwrap(),
        json!([])
    );
    {
        let recalls = hook.recalls.lock().unwrap();
        assert_eq!(recalls.len(), 4);
        assert_eq!(recalls[3].target_id, None);
        assert_eq!(recalls[3].payload, json!({}));
    }
    assert_eq!(
        brain.snapshot().balanced_recall.temporal.beta(),
        failures_before_miss + 1.0
    );

    selection["fields"] = json!(["unknown_field"]);
    assert!(registry.dispatch("memory.recall", selection).await.is_err());
    assert_eq!(hook.recalls.lock().unwrap().len(), 4);
    assert_eq!(brain.snapshot().balanced_recall.total_events, before + 4);
}
