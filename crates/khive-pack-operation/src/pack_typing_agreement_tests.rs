//! The frontier and `conform` on the bound version read the records written before a typing
//! record (ADR-222 A15.9, A27.2) by one reading. In each case below, a record either read keeps
//! the other keeps the same, and the only record `conform` keeps that the frontier leaves out is
//! an act with no step, which `conform` lists as unplaced.

use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::{Namespace, Pack};
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

use super::super::OperationPack;
use super::{conform_names, copy, typed_view, Applied, Payload, Target};

const TYPES: &str = "agreement-types";
const OFFICE: &str = "local";
const D0: &str = "2001-01-01T00:00:00Z";
const D1: &str = "2001-01-02T00:00:00Z";
const D2: &str = "2001-01-03T00:00:00Z";

fn who(namespace: &str, actor: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.to_owned(),
        actor_id: Some(actor.to_owned()),
        visible_namespaces: vec![TYPES.to_owned()],
        ..Default::default()
    }
}

fn author() -> RequestIdentity {
    who(TYPES, "type-author")
}

fn clerk() -> RequestIdentity {
    who(OFFICE, "clerk-1")
}

fn auditor() -> RequestIdentity {
    who(OFFICE, "auditor-1")
}

/// One step after another, the second the outcome.
fn review() -> Value {
    json!({"id": "review", "version": 1,
        "slots": [{"name": "office", "kind": "person", "role": "clerk"}],
        "steps": [{"name": "prepare", "by": "office"},
            {"name": "issue", "by": "office", "after": ["prepare"], "outcome": true}],
        "approvers": {"slot:office": ["auditor"], "outcome": ["auditor"]}})
}

/// review with a variant: `local` is asked once `prepare` is done.
fn routed() -> Value {
    json!({"id": "routed", "version": 1,
        "slots": [{"name": "office", "kind": "person", "role": "clerk"}],
        "steps": [{"name": "prepare", "by": "office"}, {"name": "local", "by": "office"},
            {"name": "issue", "by": "office", "after": ["prepare"], "outcome": true}],
        "variants": [{"name": "town", "when": [{"step": {"name": "prepare", "done": true}}],
            "steps": ["local"]}],
        "approvers": {"slot:office": ["auditor"], "outcome": ["auditor"]}})
}

/// Two slots of different roles: `office` (clerk) prepares and issues, `desk` (reviewer) checks.
fn split() -> Value {
    json!({"id": "split", "version": 1,
        "slots": [{"name": "office", "kind": "person", "role": "clerk"},
            {"name": "desk", "kind": "person", "role": "reviewer"}],
        "steps": [{"name": "prepare", "by": "office"},
            {"name": "check", "by": "desk", "after": ["prepare"]},
            {"name": "issue", "by": "office", "after": ["check"], "outcome": true}],
        "approvers": {"slot:office": ["auditor"], "slot:desk": ["auditor"],
            "outcome": ["auditor"]}})
}

fn act(key: &str, act_type: &str, observed_at: &str) -> Value {
    json!({"kind": "act", "key": key, "act_type": act_type, "by": "me",
        "observed_at": observed_at})
}

fn reviewer_binding() -> Value {
    json!({"kind": "binding", "key": "bind-other", "slot": "me",
        "identity": {"kind": "person", "key": "r1"}, "role": "reviewer", "observed_at": D0})
}

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
}

impl Store {
    /// review, routed and split published and approved, and a word list in the office whose
    /// `returned` sends an act back.
    async fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("type-author".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("type-author".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self { registry, runtime };
        for identity in [author(), clerk()] {
            store
                .call(
                    identity,
                    "forms.load",
                    json!({"document": {
                        "form_id": "AGREEMENT-TERMS", "revision": "r1", "title": "Agreement terms",
                        "source": {"url": "https://forms.example/agreement.pdf",
                            "sha256": "7".repeat(64)},
                        "terms": {"kinds": ["person"], "roles": ["clerk", "reviewer"]},
                        "fields": [], "items": []}}),
                )
                .await;
        }
        store
            .call(
                author(),
                "operation.define",
                json!({"document": {"operation_types": [review(), routed(), split()]}}),
            )
            .await;
        store
            .call(
                clerk(),
                "operation.define",
                json!({"document": {
                    "approver_list": {"version": 1,
                        "approvers": [{"actor": "auditor-1", "roles": ["auditor"]}]},
                    "word_list": {"version": 1,
                        "words": [{"word": "returned", "means": "sent_back"}]}}}),
            )
            .await;
        for type_id in ["review", "routed", "split"] {
            let contract = store
                .call(
                    auditor(),
                    "operation.contract",
                    json!({"type": type_id, "version": 1, "type_namespace": TYPES}),
                )
                .await;
            for part in contract["parts"].as_array().expect("parts") {
                store
                    .call(
                        auditor(),
                        "operation.approve",
                        json!({"type": type_id, "version": 1, "type_namespace": TYPES,
                            "part": part["part"], "part_digest": part["digest"],
                            "role": "auditor"}),
                    )
                    .await;
            }
        }
        store
    }

    async fn call(&self, identity: RequestIdentity, verb: &str, mut params: Value) -> Value {
        if let Value::Object(map) = &mut params {
            map.insert("namespace".to_owned(), json!(identity.namespace));
        }
        let shown = params.to_string();
        self.registry
            .dispatch_with_identity(verb, params, Some(identity))
            .await
            .unwrap_or_else(|error| panic!("{verb} {shown}: {error}"))
    }

    /// An operation of the office opened with no type, the clerk bound to the slot `me`, holding
    /// `before`, then typed to version 1 of `type_id`, then holding `after`. Returns how many
    /// records `conform` keeps that the frontier leaves out, after checking that the two reads
    /// agree on every other record.
    async fn agree(&self, case: &str, type_id: &str, before: &[Value], after: &[Value]) -> usize {
        let opened = self
            .call(clerk(), "operation.open", json!({"observed_at": D0}))
            .await;
        let operation = opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned();
        let mut items = vec![json!({"kind": "binding", "key": "bind-me", "slot": "me",
            "identity": {"kind": "person", "key": "c1"}, "role": "clerk", "observed_at": D0})];
        items.extend(before.iter().cloned());
        for batch in [
            Value::Array(items),
            json!([{"kind": "typing", "key": "type-it", "type": type_id, "version": 1,
                "type_namespace": TYPES, "observed_at": D2}]),
            Value::Array(after.to_vec()),
        ] {
            if batch.as_array().is_some_and(Vec::is_empty) {
                continue;
            }
            self.call(
                clerk(),
                "operation.record",
                json!({"operation": operation, "items": batch}),
            )
            .await;
        }

        let pack = OperationPack::new(self.runtime.clone());
        let token = self
            .runtime
            .authorize_with_visibility(
                Namespace::parse(OFFICE).expect("namespace"),
                vec![Namespace::parse(TYPES).expect("types namespace")],
            )
            .expect("token for the office and its types");
        let target = pack
            .load_target(&operation, &token)
            .await
            .expect("the operation");
        let Target::Typed(loaded) = &target else {
            panic!("{case}: the operation is typed");
        };
        let from = loaded
            .typed_by
            .as_ref()
            .expect("typed by a typing record")
            .sequence;
        let records = pack
            .applied_for_id(&operation, i64::MAX, false)
            .await
            .expect("the operation's records");
        let frontier: Vec<Applied> = typed_view(loaded, records.iter().map(copy).collect())
            .unwrap_or_else(|error| panic!("{case}: the frontier's read: {error}"));
        let conform: Vec<Applied> = conform_names(&target, &loaded.definition, records, true)
            .unwrap_or_else(|error| panic!("{case}: conform's read: {error}"));

        let mut unplaced = 0;
        for record in &conform {
            match frontier
                .iter()
                .find(|held| held.sequence == record.sequence)
            {
                Some(held) => assert_eq!(
                    held.payload, record.payload,
                    "{case}: record {} is read differently",
                    record.sequence
                ),
                None => {
                    assert!(
                        record.sequence < from,
                        "{case}: conform keeps record {} after the typing record that the frontier leaves out",
                        record.sequence
                    );
                    assert!(
                        matches!(&record.payload,
                            Payload::Act { step: None, steps, placed: None, .. } if steps.is_empty()),
                        "{case}: conform keeps record {} that the frontier leaves out: {:?}",
                        record.sequence,
                        record.payload
                    );
                    unplaced += 1;
                }
            }
        }
        for held in &frontier {
            assert!(
                conform
                    .iter()
                    .any(|record| record.sequence == held.sequence),
                "{case}: the frontier keeps record {} that conform leaves out",
                held.sequence
            );
        }
        unplaced
    }
}

/// A case name, the type the operation is typed to, the records before and after
/// the typing record, and how many earlier acts conform keeps with no step.
type Case = (&'static str, &'static str, Vec<Value>, Vec<Value>, usize);

#[tokio::test]
async fn conform_and_the_frontier_read_the_records_before_a_typing_record_alike() {
    let store = Store::new().await;
    let returned = json!({"kind": "observation", "key": "sent-back", "word": "returned",
        "producer": "registry", "about": ["act-prepare"], "observed_at": D1});
    let later_prepare = json!({"kind": "act", "key": "act-prepare", "step": "prepare",
        "observed_at": D0});
    let cases: [Case; 6] = [
        (
            "an earlier act that fits",
            "review",
            vec![act("act-prepare", "prepare", D1)],
            vec![],
            0,
        ),
        (
            "an earlier act that fits no step",
            "review",
            vec![
                act("act-prepare", "prepare", D1),
                act("act-file", "file", D1),
            ],
            vec![],
            1,
        ),
        (
            "a binding of another role written after the act",
            "split",
            vec![act("act-prepare", "prepare", D1), reviewer_binding()],
            vec![],
            0,
        ),
        (
            "a binding of another role written before the act",
            "split",
            vec![reviewer_binding(), act("act-prepare", "prepare", D1)],
            vec![],
            1,
        ),
        (
            "a variant a later act decides",
            "routed",
            vec![act("act-local", "local", D2)],
            vec![later_prepare],
            1,
        ),
        (
            "a sent-back observation whose word the version lacks",
            "review",
            vec![act("act-prepare", "prepare", D1), returned],
            vec![],
            0,
        ),
    ];
    for (case, type_id, before, after, expected) in cases {
        let unplaced = store.agree(case, type_id, &before, &after).await;
        assert_eq!(unplaced, expected, "{case}");
    }
}
