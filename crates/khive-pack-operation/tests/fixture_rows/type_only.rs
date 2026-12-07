use super::*;

const REVIEWER: &str = "type-only-reviewer";

async fn as_reviewer(
    store: &Store,
    verb: &str,
    mut params: Value,
    type_only: bool,
) -> Result<Value, RuntimeError> {
    if type_only {
        params["namespace"] = json!(TYPES);
    }
    store
        .registry
        .dispatch_with_identity(
            verb,
            params,
            Some(RequestIdentity {
                namespace: TYPES.into(),
                actor_id: Some(REVIEWER.into()),
                visible_namespaces: vec![TYPES.into()],
                ..Default::default()
            }),
        )
        .await
}

pub(super) async fn exercise(fixture: &Fixture, case: &Case) {
    assert!(case.setup.is_empty() && case.given.is_none() && case.expected.is_none());
    assert!(case.roundtrip_from.is_none());
    assert_ne!(REVIEWER, WRITER);
    let source_row = case
        .type_only_from
        .as_deref()
        .expect("type-only source row");
    let source = fixture
        .cases
        .iter()
        .find(|candidate| candidate.row == source_row)
        .expect("type-only source must name an existing fixture case");
    assert!(
        source.roundtrip_from.is_none()
            && source.type_only_from.is_none()
            && !source.setup.is_empty()
    );
    let store = Store::new();
    setup_case(&store, fixture, source).await;
    let before = store
        .call(&case.row, "operation.export_records", json!({}), false)
        .await;
    let operations = before["operations"]
        .as_array()
        .expect("exported operations");
    assert_eq!(operations.len(), 1);
    let operation = &operations[0];
    assert_eq!(operation["definition"]["id"], "account-move");
    let id = operation["operation_id"].as_str().expect("operation ID");
    let records = operation["records"].as_array().expect("exported records");
    assert_eq!(
        records.len(),
        13,
        "the real account-move history is populated"
    );
    let owner = records
        .iter()
        .find(|record| record["kind"] == "binding" && record["payload"]["slot"] == "owner")
        .expect("recorded owner")["payload"]["identity"]
        .clone();

    let historical = source
        .setup
        .iter()
        .find(|step| step.verb == "operation.frontier")
        .expect("independently checked historical frontier");
    let as_of = historical.args["as_of"].as_str().expect("historical time");
    let read_args = json!({"operation": id, "as_of": as_of});
    let bind_args = json!({
        "operation": id, "slot": "owner", "identity": owner,
        "key": "type-only-row13-binding"
    });
    for (verb, args) in [
        ("operation.frontier", read_args.clone()),
        ("operation.check", read_args.clone()),
        ("operation.bind", bind_args),
    ] {
        let error = as_reviewer(&store, verb, args, true)
            .await
            .expect_err("a type-only token must not reach the operation");
        assert!(
            matches!(error, RuntimeError::NotFound(_)),
            "{verb}: {error}"
        );
    }

    // Only the explicit read scope changes; the independent reviewer and read arguments stay.
    for verb in ["operation.frontier", "operation.check"] {
        let expected = store.call(&case.row, verb, read_args.clone(), false).await;
        let actual = as_reviewer(&store, verb, read_args.clone(), false)
            .await
            .expect("the same reviewer reads the operation in the default scope");
        assert_eq!(
            actual, expected,
            "{verb}: complete reply differs from the writer's read"
        );
        assert_eq!(actual["operation_id"], id);
        assert!(actual["records_applied"].as_u64().unwrap() > 0);
        if verb == "operation.frontier" {
            let Expect::Ok { ok } = &historical.expect else {
                panic!("historical frontier must have its independent positive oracle");
            };
            assert_fields(&case.row, "type-only positive frontier", &actual, ok);
            assert!(!actual["items"].as_array().unwrap().is_empty());
            assert_eq!(actual["complete"], false);
        }
    }
    let after = store
        .call(&case.row, "operation.export_records", json!({}), false)
        .await;
    assert_eq!(
        after, before,
        "reads and the refused binding change no history"
    );
}
