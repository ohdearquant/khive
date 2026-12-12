//! The empty arrays an operation read returns stay in its reply under every presentation,
//! the agent presentation included, which drops an empty array a verb does not declare.

use khive_mcp::{server::KhiveMcpServer, tools::request::RequestParams};
use khive_runtime::{KhiveRuntime, RuntimeConfig};
use serde_json::{json, Value};

fn server() -> KhiveMcpServer {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: ["kg", "forms", "operation"]
            .iter()
            .map(|pack| pack.to_string())
            .collect(),
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    KhiveMcpServer::new(runtime).unwrap()
}

async fn result(server: &KhiveMcpServer, ops: &str, presentation: &str) -> Value {
    let response = server
        .dispatch_request_local(RequestParams {
            ops: ops.to_owned(),
            presentation: Some(presentation.into()),
            format: Some("json".into()),
            ..RequestParams::default()
        })
        .await
        .unwrap();
    let response: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(response["results"][0]["ok"], true, "{response}");
    response["results"][0]["result"].clone()
}

async fn assert_empty(server: &KhiveMcpServer, ops: &str, members: &[&str]) {
    for presentation in ["agent", "verbose", "human"] {
        let reply = result(server, ops, presentation).await;
        for member in members {
            assert_eq!(
                reply.get(*member),
                Some(&json!([])),
                "{ops} under {presentation} gives {member} empty: {reply}"
            );
        }
    }
}

/// The reply under the default presentation: no presentation named on the request.
async fn default_result(server: &KhiveMcpServer, ops: &str) -> Value {
    let response = server
        .dispatch_request_local(RequestParams {
            ops: ops.to_owned(),
            format: Some("json".into()),
            ..RequestParams::default()
        })
        .await
        .unwrap();
    let response: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(response["results"][0]["ok"], true, "{response}");
    response["results"][0]["result"].clone()
}

#[tokio::test]
async fn forms_terms_keeps_each_roles_issuer_classes_in_default_presentation() {
    let server = server();
    let document = json!({
        "form_id": "ISSUER-TERMS", "revision": "1", "title": "Issuer terms",
        "source": {"url": "https://forms.example/issuer-terms.pdf", "sha256": "e".repeat(64)},
        "terms": {"roles": ["applicant", {"name": "office", "issuer_classes": ["agency"]}]}
    });
    result(
        &server,
        &format!("forms.load(document={document})"),
        "verbose",
    )
    .await;
    let reply = default_result(&server, "forms.terms()").await;
    let roles = reply["terms"]["roles"].as_array().expect("role terms");
    for (name, expected) in [("applicant", json!([])), ("office", json!(["agency"]))] {
        let role = roles
            .iter()
            .find(|role| role["name"] == name)
            .unwrap_or_else(|| panic!("missing {name}: {reply}"));
        assert_eq!(role.get("issuer_classes"), Some(&expected), "{reply}");
    }
}

#[tokio::test]
async fn empty_operation_read_arrays_survive_every_presentation() {
    let server = server();
    // A store with no operation: no header, no group, no refusal.
    assert_empty(&server, "operation.list()", &["headers"]).await;
    assert_empty(&server, "operation.traces()", &["groups", "refused"]).await;
    assert_empty(
        &server,
        r#"operation.traces(voided="drop")"#,
        &["groups", "refused"],
    )
    .await;

    // An operation with no record: no element, and nothing sent back or left out.
    let opened = result(&server, "operation.open()", "verbose").await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    assert_empty(
        &server,
        &format!(r#"operation.trace(operation="{operation}")"#),
        &["elements", "sent_back"],
    )
    .await;
    assert_empty(
        &server,
        &format!(r#"operation.trace(operation="{operation}", voided="drop")"#),
        &["elements", "left_out"],
    )
    .await;

    // Its frontier, opened with no type and reading no form: no item, group or graph edge,
    // no step assessed and no form revision read (ADR-222 A32.5).
    assert_empty(
        &server,
        &format!(r#"operation.frontier(operation="{operation}")"#),
        &[
            "form_revisions",
            "graph",
            "groups",
            "issuer_unmapped",
            "items",
            "steps",
        ],
    )
    .await;
    let frontier = format!(r#"operation.frontier(operation="{operation}")"#);
    let reply = default_result(&server, &frontier).await;
    assert_eq!(reply.get("issuer_unmapped"), Some(&json!([])), "{reply}");
}

#[tokio::test]
async fn an_unmapped_issuer_is_visible_when_the_document_meets_the_line() {
    let server = server();
    for document in [
        json!({
            "form_id": "LICENSE", "revision": "1", "title": "License",
            "source": {"url": "https://forms.example/license.pdf", "sha256": "a".repeat(64)},
            "document_type": {"id": "license", "name": "License", "origin": "third_party", "issuer_class": "agency"}
        }),
        json!({
            "form_id": "APPLICATION", "revision": "1", "title": "Application",
            "source": {"url": "https://forms.example/application.pdf", "sha256": "b".repeat(64)},
            "document_type": {"id": "application", "name": "Application", "origin": "applicant"},
            "items": [{"label": "License", "page": 1, "order": 1, "item_kind": "attachment",
                "relation": "requires", "filled_by": "applicant", "document_type": "license", "necessity": "required"}]
        }),
    ] {
        result(
            &server,
            &format!("forms.load(document={document})"),
            "verbose",
        )
        .await;
    }
    let opened = result(&server, "operation.open()", "verbose").await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let items = json!([{"kind":"document", "key":"license", "document_type":"license",
        "reference":"copy", "digest":format!("sha256:{}", "c".repeat(64))}]);
    result(
        &server,
        &format!(r#"operation.record(operation="{operation}", items={items})"#),
        "verbose",
    )
    .await;
    let ops = format!(r#"operation.frontier(operation="{operation}", forms=["APPLICATION"])"#);
    let canonical = result(&server, &ops, "verbose").await;
    let agent = default_result(&server, &ops).await;
    for reply in [&canonical, &agent] {
        let unmapped = reply["issuer_unmapped"].as_array().expect("unmapped array");
        assert_eq!(unmapped.len(), 1, "{reply}");
        assert_eq!(unmapped[0]["issuer_class"], "agency", "{reply}");
        assert_eq!(unmapped[0]["document_type"], "license", "{reply}");
        assert_eq!(unmapped[0]["form"], "APPLICATION", "{reply}");
        assert!(
            reply["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["kind"] != "document_missing"),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn typed_frontier_keeps_unmapped_issuers_in_default_and_canonical_replies() {
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        packs: ["kg", "forms", "operation"]
            .iter()
            .map(|pack| pack.to_string())
            .collect(),
        visible_namespaces: vec![khive_runtime::Namespace::parse("types").unwrap()],
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let server = KhiveMcpServer::new(runtime).unwrap();
    for document in [
        json!({"form_id":"LICENSE", "revision":"1", "title":"License",
            "source":{"url":"https://forms.example/license.pdf", "sha256":"a".repeat(64)},
            "document_type":{"id":"license", "name":"License", "origin":"third_party", "issuer_class":"agency"}}),
        json!({"form_id":"APPLICATION", "revision":"1", "title":"Application",
            "source":{"url":"https://forms.example/application.pdf", "sha256":"b".repeat(64)},
            "document_type":{"id":"application", "name":"Application", "origin":"applicant"},
            "items":[{"label":"License", "page":1, "order":1, "item_kind":"attachment",
                "relation":"requires", "filled_by":"applicant", "document_type":"license", "necessity":"required"}]}),
    ] {
        result(
            &server,
            &format!(r#"forms.load(document={document}, namespace="types")"#),
            "verbose",
        )
        .await;
    }
    let document = json!({"operation_types":[
        {"id":"plain", "version":1, "slots":[{"name":"office"}],
            "steps":[{"name":"issue", "by":"office", "outcome":true}]},
        {"id":"permit", "version":1, "slots":[{"name":"office"}],
            "steps":[{"name":"submit", "by":"office", "document_type":"application", "documents_required":true, "outcome":true}]}
    ]});
    result(
        &server,
        &format!(r#"operation.define(document={document}, namespace="types")"#),
        "verbose",
    )
    .await;

    for (type_id, expected) in [("plain", 0), ("permit", 1)] {
        let opened = result(
            &server,
            &format!(r#"operation.open(type="{type_id}", type_namespace="types", bindings={{"office":{{"kind":"person","key":"clerk"}}}})"#),
            "verbose",
        )
        .await;
        let operation = opened["operation_id"].as_str().expect("operation id");
        let ops = format!(r#"operation.frontier(operation="{operation}")"#);
        for reply in [
            result(&server, &ops, "verbose").await,
            default_result(&server, &ops).await,
        ] {
            let entries = reply["issuer_unmapped"]
                .as_array()
                .expect("issuer_unmapped retained");
            assert_eq!(entries.len(), expected, "{reply}");
            if expected == 1 {
                assert_eq!(entries[0]["issuer_class"], "agency", "{reply}");
                assert_eq!(entries[0]["document_type"], "license", "{reply}");
            }
        }
        let check = format!(r#"operation.check(operation="{operation}")"#);
        for reply in [
            result(&server, &check, "verbose").await,
            default_result(&server, &check).await,
        ] {
            assert!(reply.get("issuer_unmapped").is_none(), "{reply}");
        }
    }
}

#[tokio::test]
async fn an_unbound_issuer_role_keeps_its_empty_identities_in_default_presentation() {
    let server = server();
    for document in [
        json!({
            "form_id": "LICENSE", "revision": "1", "title": "License",
            "source": {"url": "https://forms.example/license.pdf", "sha256": "a".repeat(64)},
            "document_type": {"id": "license", "name": "License", "origin": "third_party", "issuer_class": "agency"},
            "terms": {"roles": [{"name": "office", "issuer_classes": ["agency"]}]}
        }),
        json!({
            "form_id": "APPLICATION", "revision": "1", "title": "Application",
            "source": {"url": "https://forms.example/application.pdf", "sha256": "b".repeat(64)},
            "document_type": {"id": "application", "name": "Application", "origin": "applicant"},
            "items": [{"label": "License", "page": 1, "order": 1, "item_kind": "attachment",
                "relation": "requires", "filled_by": "applicant", "document_type": "license", "necessity": "required"}]
        }),
    ] {
        result(
            &server,
            &format!("forms.load(document={document})"),
            "verbose",
        )
        .await;
    }
    let opened = result(&server, "operation.open()", "verbose").await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let ops = format!(r#"operation.frontier(operation="{operation}", forms=["APPLICATION"])"#);
    for reply in [
        result(&server, &ops, "verbose").await,
        default_result(&server, &ops).await,
    ] {
        assert_eq!(
            reply["items"][0]["supplier"],
            json!({"issuer_class": "agency", "roles": [{"role": "office", "identities": []}]}),
            "{reply}"
        );
        assert_eq!(
            reply["groups"][0]["supplier"]["roles"][0]["identities"],
            json!([]),
            "{reply}"
        );
    }
    let items = json!([{"kind":"document", "key":"license", "document_type":"license",
        "reference":"copy", "digest":format!("sha256:{}", "c".repeat(64))}]);
    result(
        &server,
        &format!(r#"operation.record(operation="{operation}", items={items})"#),
        "verbose",
    )
    .await;
    for reply in [
        result(&server, &ops, "verbose").await,
        default_result(&server, &ops).await,
    ] {
        assert_eq!(
            reply["items"][0]["unattested"][0].get("issued_by"),
            Some(&Value::Null),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn forms_export_keeps_an_explicit_empty_issuer_declaration() {
    let server = server();
    let document = json!({
        "form_id": "ISSUER", "revision": "1", "title": "Issuer",
        "source": {"url": "https://forms.example/issuer.pdf", "sha256": "d".repeat(64)},
        "terms": {"roles": [{"name": "office", "issuer_classes": []}]}
    });
    result(
        &server,
        &format!("forms.load(document={document})"),
        "verbose",
    )
    .await;
    let export = default_result(&server, "forms.export()").await;
    assert_eq!(export["format"], "khive.forms/4");
    let form = export["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["type"] == "form")
        .expect("exported form");
    assert_eq!(
        form["properties"]["role_issuer_classes"][0]["issuer_classes"],
        json!([])
    );
}

#[tokio::test]
async fn check_findings_stay_listed_empty_and_not() {
    let server = server();
    let opened = result(&server, "operation.open()", "verbose").await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let check = format!(r#"operation.check(operation="{operation}")"#);
    assert_empty(&server, &check, &["findings"]).await;
    let reply = default_result(&server, &check).await;
    assert_eq!(reply.get("findings"), Some(&json!([])), "{reply}");

    let items = json!([{"kind": "fact", "key": "one", "field": "unknown", "value": 1,
        "observed_at": "2020-01-01T00:00:00Z"}]);
    result(
        &server,
        &format!(r#"operation.record(operation="{operation}", items={items})"#),
        "verbose",
    )
    .await;
    for presentation in ["agent", "verbose"] {
        let reply = result(&server, &check, presentation).await;
        assert_eq!(
            reply["findings"].as_array().map(Vec::len),
            Some(1),
            "{reply}"
        );
        assert_eq!(reply["findings"][0]["kind"], "field_not_loaded", "{reply}");
    }
}

#[tokio::test]
async fn exported_operations_stay_listed_empty_and_not() {
    let server = server();
    assert_empty(&server, "operation.export_records()", &["operations"]).await;
    let reply = default_result(&server, "operation.export_records()").await;
    assert_eq!(reply.get("operations"), Some(&json!([])), "{reply}");

    result(&server, "operation.open()", "verbose").await;
    for presentation in ["agent", "verbose"] {
        let reply = result(&server, "operation.export_records()", presentation).await;
        assert_eq!(
            reply["operations"].as_array().map(Vec::len),
            Some(1),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn operation_facts_stay_listed_empty_and_not() {
    let server = server();
    let opened = result(&server, "operation.open()", "verbose").await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let facts = format!(r#"operation.facts(operation="{operation}")"#);
    assert_empty(&server, &facts, &["facts"]).await;
    let reply = default_result(&server, &facts).await;
    assert_eq!(reply.get("facts"), Some(&json!([])), "{reply}");

    let items = json!([{"kind": "fact", "key": "one", "field": "unknown", "value": 1,
        "observed_at": "2020-01-01T00:00:00Z"}]);
    result(
        &server,
        &format!(r#"operation.record(operation="{operation}", items={items})"#),
        "verbose",
    )
    .await;
    for presentation in ["agent", "verbose"] {
        let reply = result(&server, &facts, presentation).await;
        assert_eq!(reply["facts"].as_array().map(Vec::len), Some(1), "{reply}");
        assert_eq!(reply["facts"][0]["field"], "unknown", "{reply}");
    }
}

#[tokio::test]
async fn operation_goals_stay_listed_empty_and_not() {
    let server = server();
    let opened = result(&server, "operation.open()", "verbose").await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let get = format!(r#"operation.get(id="{operation}")"#);
    assert_empty(&server, &get, &["goals"]).await;
    let reply = default_result(&server, &get).await;
    assert_eq!(reply.get("goals"), Some(&json!([])), "{reply}");

    let document = json!({"goal_list": {"version": 1, "goals": [{"term": "zoning permit"}]}});
    result(
        &server,
        &format!("operation.define(document={document})"),
        "verbose",
    )
    .await;
    let opened = result(
        &server,
        r#"operation.open(goals=["zoning permit"])"#,
        "verbose",
    )
    .await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let get = format!(r#"operation.get(id="{operation}")"#);
    for presentation in ["agent", "verbose"] {
        let reply = result(&server, &get, presentation).await;
        assert_eq!(reply["goals"], json!(["zoning permit"]), "{reply}");
    }
}

#[tokio::test]
async fn forms_check_lists_stay_listed_empty_and_not() {
    let server = server();
    let empty = json!({
        "form_id": "EMPTY", "revision": "1", "title": "Empty form",
        "source": {"url": "https://example.invalid/empty.pdf", "sha256": "1".repeat(64)}
    });
    result(&server, &format!("forms.load(document={empty})"), "verbose").await;
    let ops = r#"forms.check(forms=["EMPTY"])"#;
    let lists = ["findings", "learned_rules", "requiring"];
    assert_empty(&server, ops, &lists).await;
    let reply = default_result(&server, ops).await;
    for list in lists {
        assert_eq!(reply.get(list), Some(&json!([])), "{list}: {reply}");
    }

    let support = json!({
        "form_id": "SUPPORT", "revision": "1", "title": "Supporting form",
        "source": {"url": "https://example.invalid/support.pdf", "sha256": "2".repeat(64)},
        "document_type": {"id": "supporting", "name": "Supporting document", "origin": "applicant"},
        "terms": {"kinds": ["party"], "roles": ["applicant"]}
    });
    result(
        &server,
        &format!("forms.load(document={support})"),
        "verbose",
    )
    .await;
    let populated = json!({
        "form_id": "ASK", "revision": "1", "title": "Application",
        "source": {"url": "https://example.invalid/ask.pdf", "sha256": "3".repeat(64)},
        "fields": [
            {"name": "Name", "definition": "The applicant's name", "value_type": "text"},
            {"name": "Trigger", "definition": "The triggering fact", "value_type": "text"},
            {"name": "Support", "definition": "The supporting evidence", "value_type": "text"}
        ],
        "items": [
            {"label": "Name", "page": 1, "order": 1, "item_kind": "text",
                "filled_by": "applicant", "field": "Name", "necessity": "required"},
            {"label": "Supporting copy", "page": 1, "order": 2, "item_kind": "attachment",
                "relation": "requires", "filled_by": "applicant", "document_type": "supporting"},
            {"label": "Trigger", "page": 1, "order": 3, "item_kind": "text",
                "filled_by": "applicant", "field": "Trigger", "necessity": "optional"},
            {"label": "Support", "page": 1, "order": 4, "item_kind": "text",
                "filled_by": "applicant", "field": "Support", "necessity": "optional"}
        ],
        "rules": [{"text": "Support may be needed", "origin": "learned",
            "evidence": ["operation-record:example"], "depends_on": [{"field": "Trigger"}],
            "enables": [{"item": "Support"}]}]
    });
    result(
        &server,
        &format!("forms.load(document={populated})"),
        "verbose",
    )
    .await;
    for presentation in ["agent", "verbose"] {
        let reply = result(&server, r#"forms.check(forms=["ASK"])"#, presentation).await;
        for list in lists {
            assert!(
                !reply[list].as_array().expect(list).is_empty(),
                "{list}: {reply}"
            );
        }
    }
}

#[tokio::test]
async fn empty_propose_arrays_survive_every_presentation() {
    let server = server();
    let form = json!({
        "form_id": "PR-1",
        "revision": "2030-01",
        "title": "Permit",
        "source": {"url": "https://forms.example/PR-1.pdf", "sha256": "6".repeat(64)},
        "document_type": {"id": "permit", "name": "Permit", "origin": "applicant"},
        "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
        "terms": {"kinds": ["person"], "roles": ["applicant"]},
        "fields": [{"name": "parcel number", "definition": "The number of the parcel.",
            "value_type": "text"}],
        "items": [{"label": "Field", "page": 1, "order": 1, "item_kind": "text",
            "about": "applicant", "filled_by": "applicant", "field": "parcel number"}]
    });
    result(&server, &format!("forms.load(document={form})"), "verbose").await;
    for document in [
        json!({"goal_list": {"version": 1, "goals": [{"term": "zoning permit"}]}}),
        json!({"word_list": {"version": 1, "words": [{"word": "granted", "means": "reached"}]}}),
    ] {
        result(
            &server,
            &format!("operation.define(document={document})"),
            "verbose",
        )
        .await;
    }
    let opened = result(
        &server,
        r#"operation.open(goals=["zoning permit"])"#,
        "verbose",
    )
    .await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let items = json!([
        {"kind": "binding", "key": "b1", "slot": "applicant",
            "identity": {"kind": "person", "key": "a1"}, "role": "applicant",
            "observed_at": "2030-01-01T00:00:00Z"},
        {"kind": "act", "key": "a1", "act_type": "submit", "by": "applicant",
            "observed_at": "2030-01-02T00:00:00Z"},
        {"kind": "observation", "key": "o1", "word": "granted", "producer": "registry",
            "observed_at": "2030-01-03T00:00:00Z"},
    ]);
    result(
        &server,
        &format!(r#"operation.record(operation="{operation}", items={items})"#),
        "verbose",
    )
    .await;
    let traces = result(
        &server,
        r#"operation.traces(goal="zoning permit")"#,
        "verbose",
    )
    .await;
    let key = traces["groups"][0]["key"].as_str().expect("trace key");
    // A whole group, no unbound fact and a single step: three of the four roots are empty. Each
    // presentation proposes another type, as the same proposal made again is refused.
    for presentation in ["agent", "verbose", "human"] {
        let reply = result(
            &server,
            &format!(
                r#"operation.propose(goal="zoning permit", trace="{key}", type="permit-{presentation}", approvers={{"slot:applicant": ["clerk"], "outcome": ["clerk"]}})"#
            ),
            presentation,
        )
        .await;
        for member in ["order_not_observed", "partial", "unbound"] {
            assert_eq!(
                reply.get(member),
                Some(&json!([])),
                "propose under {presentation} gives {member} empty: {reply}"
            );
        }
    }
}

#[tokio::test]
async fn printed_form_identifiers_keep_their_text_in_default_presentation() {
    let source = server();
    let form = json!({
        "form_id": "PRINT-1",
        "revision": "1",
        "title": "Printed form",
        "printed_number": "2026-01-02T03:04:05-05:00",
        "printed_edition": "",
        "source": {"url": "https://forms.example/print-1.pdf", "sha256": "6".repeat(64)}
    });
    result(&source, &format!("forms.load(document={form})"), "verbose").await;

    for (ops, member) in [
        (r#"forms.subjects(form="PRINT-1")"#, "form"),
        (r#"forms.neighbourhood(node="PRINT-1")"#, "node"),
    ] {
        let response = source
            .dispatch_request_local(RequestParams {
                ops: ops.to_owned(),
                format: Some("json".into()),
                ..RequestParams::default()
            })
            .await
            .unwrap();
        let response: Value = serde_json::from_str(&response).unwrap();
        assert_eq!(response["results"][0]["ok"], true, "{response}");
        let view = &response["results"][0]["result"][member];
        assert_eq!(
            view["printed_number"], "2026-01-02T03:04:05-05:00",
            "{view}"
        );
        assert_eq!(view["printed_edition"], "", "{view}");
    }

    let response = source
        .dispatch_request_local(RequestParams {
            ops: "forms.export()".to_owned(),
            format: Some("json".into()),
            ..RequestParams::default()
        })
        .await
        .unwrap();
    let response: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(response["results"][0]["ok"], true, "{response}");
    let exported = &response["results"][0]["result"];
    let form = exported["nodes"]
        .as_array()
        .expect("export nodes")
        .iter()
        .find(|node| node["type"] == "form")
        .expect("exported form");
    assert_eq!(
        form["properties"]["printed_number"],
        "2026-01-02T03:04:05-05:00"
    );
    assert_eq!(form["properties"]["printed_edition"], "");

    let target = server();
    let replayed = result(
        &target,
        &format!("forms.replay(document={exported})"),
        "verbose",
    )
    .await;
    assert_eq!(replayed["replayed"], true, "{replayed}");
    let subjects = result(&target, r#"forms.subjects(form="PRINT-1")"#, "verbose").await;
    assert_eq!(
        subjects["form"]["printed_number"],
        "2026-01-02T03:04:05-05:00"
    );
    assert_eq!(subjects["form"]["printed_edition"], "");
}
