use super::*;

fn source_case<'a>(fixture: &'a Fixture, case: &Case) -> &'a Case {
    assert!(case.setup.is_empty() && case.given.is_none() && case.expected.is_none());
    let source_row = case
        .roundtrip_from
        .as_deref()
        .expect("round-trip source row");
    let source = fixture
        .cases
        .iter()
        .find(|candidate| candidate.row == source_row)
        .expect("round-trip source must name an existing fixture case");
    assert!(source.roundtrip_from.is_none() && !source.setup.is_empty());
    source
}

async fn load_type_graph(store: &Store, fixture: &Fixture, source: &Case) {
    let mut previous = Value::Null;
    let mut definitions = 0;
    for step in &source.setup {
        if step.verb == "operation.open" {
            break;
        }
        assert!(matches!(
            step.verb.as_str(),
            "forms.load" | "operation.define"
        ));
        let mut args = step.args.clone();
        bind_setup_values(&mut args, &previous, &fixture.document, &source.row);
        let value = store.call(&source.row, &step.verb, args, true).await;
        let Expect::Ok { ok } = &step.expect else {
            panic!("round-trip type graph must load successfully");
        };
        let mut expected = ok.clone();
        bind_setup_values(&mut expected, &previous, &fixture.document, &source.row);
        assert_fields(&source.row, &step.verb, &value, &expected);
        definitions += usize::from(step.verb == "operation.define");
        previous = value;
    }
    assert!(definitions > 0, "round-trip requires the pinned type graph");
}

async fn records(store: &Store, row: &str) -> Value {
    store
        .call(row, "operation.export_records", json!({}), false)
        .await
}

pub(super) async fn exercise(fixture: &Fixture, case: &Case) {
    let source = source_case(fixture, case);
    let a = Store::new();
    setup_case(&a, fixture, source).await;
    let document = records(&a, &case.row).await;
    assert_eq!(document["format"], "khive.operation.records.v1");
    let operations = document["operations"]
        .as_array()
        .expect("exported operations");
    assert_eq!(operations.len(), 1, "one populated account-move operation");
    let operation = &operations[0];
    assert_eq!(operation["definition"]["id"], "account-move");
    let id = operation["operation_id"].as_str().expect("operation ID");
    let exported = operation["records"].as_array().expect("exported records");
    assert_eq!(
        exported.len(),
        13,
        "five bindings, three facts and five acts"
    );
    for (kind, expected) in [("binding", 5), ("fact", 3), ("act", 5)] {
        assert_eq!(
            exported
                .iter()
                .filter(|record| record["kind"] == kind)
                .count(),
            expected
        );
    }

    let b = Store::new();
    load_type_graph(&b, fixture, source).await;
    assert_eq!(records(&b, &case.row).await["operations"], json!([]));
    let imported = b
        .call(
            &case.row,
            "operation.import_records",
            json!({"document":document}),
            false,
        )
        .await;
    assert_eq!(imported["operations"], json!([id]));
    assert_eq!(imported["records"], exported.len());
    assert_eq!(
        records(&b, &case.row).await,
        document,
        "{}: complete records document differs",
        case.row
    );

    let mut frontiers = Vec::new();
    for step in source
        .setup
        .iter()
        .filter(|step| step.verb == "operation.frontier")
    {
        let mut args = step.args.clone();
        bind_setup_values(
            &mut args,
            &json!({"operation_id":id}),
            &fixture.document,
            &case.row,
        );
        assert!(
            args["as_of"].is_string(),
            "round-trip checks must name their historical time"
        );
        let before = a
            .call(&case.row, "operation.frontier", args.clone(), false)
            .await;
        let after = b.call(&case.row, "operation.frontier", args, false).await;
        let Expect::Ok { ok } = &step.expect else {
            panic!("historical frontier must have an independent positive oracle");
        };
        assert_fields(&case.row, "source frontier", &before, ok);
        assert_eq!(
            after, before,
            "{}: full historical frontier differs",
            case.row
        );
        frontiers.push(before);
    }
    assert_eq!(frontiers.len(), 3);
    assert_eq!(frontiers[0]["complete"], false);
    assert!(!frontiers[0]["items"].as_array().unwrap().is_empty());
    assert_eq!(frontiers[2]["complete"], true);
    assert_ne!(frontiers[0], frontiers[1]);
    assert_ne!(frontiers[1], frontiers[2]);
}

#[tokio::test]
async fn a_changed_fact_digest_refuses_the_whole_roundtrip_import() {
    let fixture: Fixture =
        serde_json::from_str(include_str!("../fixtures/domain-account-move.json")).unwrap();
    let case = fixture
        .cases
        .iter()
        .find(|case| case.row == "6892-4.9-15")
        .unwrap();
    let source = source_case(&fixture, case);
    let a = Store::new();
    setup_case(&a, &fixture, source).await;
    let original = records(&a, &case.row).await;
    let mut corrupted = original.clone();
    let fact = corrupted["operations"][0]["records"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|record| record["kind"] == "fact")
        .unwrap();
    assert!(fact["payload"]["value"].is_string());
    fact["payload"]["value"] = json!("Changed fixture fact");

    let b = Store::new();
    load_type_graph(&b, &fixture, source).await;
    let empty = records(&b, &case.row).await;
    assert_eq!(empty["operations"], json!([]));
    let error = b
        .dispatch(
            "operation.import_records",
            json!({"document":corrupted}),
            false,
        )
        .await
        .expect_err("changed payload must not retain its old digest");
    let projected = runtime_error_value(error, DomainDisposition::NotCommitted);
    assert!(
        projected["message"]
            .as_str()
            .is_some_and(|message| message.contains("record_integrity:")),
        "{projected}"
    );
    assert_eq!(projected["domain_disposition"], "not_committed");
    assert_eq!(
        records(&b, &case.row).await,
        empty,
        "a corrupt later record must publish no operation or prefix"
    );
    b.call(
        &case.row,
        "operation.import_records",
        json!({"document":original}),
        false,
    )
    .await;
    assert_eq!(
        records(&b, &case.row).await,
        original,
        "the unmodified document must still import after the refusal"
    );
}
