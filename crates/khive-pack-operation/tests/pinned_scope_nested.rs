//! Nested Forms reads on untyped Operation calls with an explicitly named namespace.
//! Removing propagation of the host scope must fail the cross-namespace resolve control.

use std::sync::{Arc, Mutex};

use khive_pack_forms as _;
use khive_pack_kg as _;
use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, Namespace,
    PackRegistry, RequestScope, RuntimeConfig, VerbRegistry, VerbRegistryBuilder, VerifiedActor,
};
use khive_storage::SqlStatement;
use khive_types::Pack;
use serde_json::{json, Value};

const X: &str = "nested-office-x";
const Y: &str = "nested-forms-y";
const ACTOR: &str = "nested-clerk";

type FormsRequest = (String, Value, Vec<String>);

#[derive(Debug, Default)]
struct Seen(Mutex<Vec<FormsRequest>>);
impl Gate for Seen {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        self.0.lock().unwrap().push((
            request.verb.clone(),
            request.args.clone(),
            request
                .read_set
                .iter()
                .map(|n| n.as_str().to_owned())
                .collect(),
        ));
        AllowAllGate.check(request)
    }
}

struct Store {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    seen: Arc<Seen>,
}
impl Store {
    fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let seen = Arc::new(Seen::default());
        let mut builder = VerbRegistryBuilder::new();
        builder.with_gate(seen.clone());
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            runtime,
            registry,
            seen,
        }
    }
    async fn call(
        &self,
        write: &str,
        read: &[&str],
        verb: &str,
        params: Value,
    ) -> Result<Value, String> {
        let scope = RequestScope::new(
            Namespace::parse(write).unwrap(),
            read.iter().map(|n| Namespace::parse(n).unwrap()).collect(),
            vec![],
        )
        .unwrap();
        self.registry
            .dispatch_as_with_scope(verb, params, VerifiedActor::new(ACTOR).unwrap(), scope)
            .await
            .map_err(|e| e.to_string())
    }
    async fn counts(&self) -> Vec<i64> {
        let mut reader = self.runtime.sql().reader().await.unwrap();
        let mut counts = Vec::new();
        for table in ["entities", "graph_edges", "operations", "operation_records"] {
            let row = reader
                .query_row(SqlStatement::new(
                    format!("SELECT COUNT(*) AS count FROM {table}"),
                    vec![],
                ))
                .await
                .unwrap()
                .unwrap();
            counts.push(row.i64("count").unwrap());
        }
        counts
    }
    fn take(&self) -> Vec<FormsRequest> {
        std::mem::take(&mut *self.seen.0.lock().unwrap())
    }
}

fn form(id: &str, role: &str, field: &str) -> Value {
    json!({"form_id":id,"revision":"1","title":id,
        "source":{"url":"https://example.invalid/form.pdf","sha256":"1".repeat(64)},
        "terms":{"kinds":["person"],"roles":[role]},
        "subjects":[{"id":"subject","kind":"person","role":role}],
        "fields":[{"name":field,"definition":"A field","value_type":"text"}],
        "items":[{"label":"Answer","page":1,"order":1,"item_kind":"text","about":"subject","filled_by":"subject","field":field,"necessity":"required"}]})
}

#[tokio::test]
async fn untyped_nested_forms_reads_keep_their_actual_scopes() {
    let store = Store::new();
    for (namespace, id, role, field) in [
        (X, "X-FORM", "x-role", "parcel"),
        (Y, "Y-FORM", "y-role", "secret-field"),
    ] {
        store
            .call(
                namespace,
                &[namespace],
                "forms.load",
                json!({"document":form(id,role,field)}),
            )
            .await
            .unwrap();
    }
    let opened = store
        .call(X, &[X, Y], "operation.open", json!({}))
        .await
        .unwrap();

    let before_y = store
        .call(Y, &[Y], "forms.export", json!({}))
        .await
        .unwrap();
    let operation = opened["operation_id"].as_str().unwrap();
    store.call(X, &[X,Y], "operation.record", json!({"operation":operation,"items":[{"kind":"fact","key":"f","field":"parcel","value":"A"}]})).await.unwrap();

    // Resolve dispatches forms.subjects and forms.terms without a namespace. Those nested
    // calls inherit the host's [X,Y] scope even though the operation selector names X.
    store.take();
    let before = store.counts().await;
    let resolved = store
        .call(
            X,
            &[X, Y],
            "operation.resolve",
            json!({"namespace":X,"operation":operation,"form":"Y-FORM"}),
        )
        .await
        .unwrap();
    assert_eq!(resolved["form"]["form_id"], "Y-FORM", "{resolved}");
    let calls = store.take();
    for verb in ["forms.subjects", "forms.terms"] {
        let call = calls
            .iter()
            .find(|(name, _, _)| name == verb)
            .unwrap_or_else(|| panic!("{verb}: {calls:?}"));
        assert!(call.1.get("namespace").is_none(), "{call:?}");
        assert_eq!(call.2, vec![X.to_owned(), Y.to_owned()], "{call:?}");
    }
    assert_eq!(store.counts().await, before);
    let direct = store
        .call(
            X,
            &[X, Y],
            "forms.subjects",
            json!({"namespace":X,"form":"Y-FORM"}),
        )
        .await;
    assert!(
        direct.is_err(),
        "direct named-X Forms read must not find Y: {direct:?}"
    );
    let hidden = store
        .call(
            X,
            &[X],
            "operation.resolve",
            json!({"namespace":X,"operation":operation,"form":"Y-FORM"}),
        )
        .await;
    assert!(
        hidden.is_err(),
        "resolve must not read Y outside the host set"
    );

    // Untyped frontier intentionally names X on each Forms request; it must assess X's form,
    // not Y, even when Y is in the host set. Its field wording exercises forms.resolve.
    store.take();
    let before = store.counts().await;
    let frontier = store
        .call(
            X,
            &[X, Y],
            "operation.frontier",
            json!({"namespace":X,"operation":operation,"forms":["X-FORM"]}),
        )
        .await
        .unwrap();
    assert_eq!(
        frontier["form_revisions"],
        json!([{"form":"X-FORM","revision":"1"}]),
        "{frontier}"
    );
    let calls = store.take();
    for verb in [
        "forms.terms",
        "forms.subjects",
        "forms.neighbourhood",
        "forms.check",
        "forms.resolve",
    ] {
        let found: Vec<_> = calls.iter().filter(|(name, _, _)| name == verb).collect();
        assert!(!found.is_empty(), "{verb}: {calls:?}");
        assert!(
            found.iter().all(|(_, args, _)| args["namespace"] == X),
            "{verb}: {found:?}"
        );
        assert!(
            found
                .iter()
                .all(|(_, _, read)| read == &vec![X.to_owned(), Y.to_owned()]),
            "{verb}: {found:?}"
        );
    }
    assert_eq!(store.counts().await, before);

    // The untyped check also performs its field neighbourhood in X explicitly.
    store.take();
    let before = store.counts().await;
    let checked = store
        .call(
            X,
            &[X, Y],
            "operation.check",
            json!({"namespace":X,"operation":operation}),
        )
        .await
        .unwrap();
    assert_eq!(checked["findings"], json!([]), "{checked}");
    let calls = store.take();
    assert!(
        calls
            .iter()
            .any(|(name, args, read)| name == "forms.neighbourhood"
                && args["namespace"] == X
                && read == &vec![X.to_owned(), Y.to_owned()]),
        "{calls:?}"
    );
    assert_eq!(store.counts().await, before);

    let terms = store
        .call(X, &[X, Y], "forms.terms", json!({"namespace":X}))
        .await
        .unwrap();
    assert!(!terms.to_string().contains("y-role"), "{terms}");
    let field = store
        .call(
            X,
            &[X, Y],
            "forms.neighbourhood",
            json!({"namespace":X,"node":"secret-field"}),
        )
        .await;
    assert!(
        field.is_err(),
        "direct named-X lookup must not find Y: {field:?}"
    );
    let candidates = store
        .call(
            X,
            &[X, Y],
            "forms.resolve",
            json!({"namespace":X,"text":"secret-field","types":["field"],"min_rung":"exact"}),
        )
        .await
        .unwrap();
    assert_eq!(candidates["hits"], json!([]), "{candidates}");
    let checked_y = store
        .call(
            X,
            &[X, Y],
            "forms.check",
            json!({"namespace":X,"forms":["Y-FORM"],"answers":[]}),
        )
        .await;
    assert!(
        checked_y.is_err(),
        "direct named-X check must not find Y: {checked_y:?}"
    );
    let after_y = store
        .call(Y, &[Y], "forms.export", json!({}))
        .await
        .unwrap();
    assert_eq!(after_y, before_y, "nested reads changed Y's Forms graph");
}
