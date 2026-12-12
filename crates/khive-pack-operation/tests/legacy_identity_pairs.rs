//! Legacy kinds and modern keys can contain colons without denoting the same identity.

use khive_pack_forms as _;
use khive_pack_kg as _;
use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{SqlStatement, SqlValue};
use khive_types::Pack;
use serde_json::{json, Value};

const TYPES: &str = "pair-types";
const OFFICE: &str = "pair-office";
const START: &str = "2001-01-01T00:00:00Z";
const START_US: i64 = 978_307_200_000_000;

fn caller(namespace: &str) -> RequestIdentity {
    let (actor, visible) = if namespace == TYPES {
        ("author", OFFICE)
    } else {
        ("clerk", TYPES)
    };
    RequestIdentity {
        namespace: namespace.into(),
        actor_id: Some(actor.into()),
        visible_namespaces: vec![visible.into()],
        owned_namespaces: vec![namespace.into()],
        ..Default::default()
    }
}

#[tokio::test]
async fn untyped_append_distinguishes_colliding_pairs_and_ignores_identity_metadata() {
    let store = Store::new().await;
    let (operation, payload, digest) = store.opened_with_legacy().await;
    let legacy_list = store
        .call(OFFICE, "operation.list", json!({"identity":legacy()}))
        .await
        .expect("list legacy pair");
    assert!(
        legacy_list["headers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|header| header["operation_id"] == operation),
        "{legacy_list}"
    );
    let modern_list = store
        .call(OFFICE, "operation.list", json!({"identity":modern()}))
        .await
        .expect("list modern pair");
    assert!(
        modern_list["headers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|header| header["operation_id"] != operation),
        "{modern_list}"
    );
    // Only the legacy pair is bound: its colon-joined rendering equals the modern pair's.
    let refused = store.record(&operation, json!([{"kind":"act", "key":"not-bound", "act_type":"review", "by":"office", "identity":modern()}])).await.expect_err("modern identity is not bound yet");
    assert!(refused.contains("act_identity_unbound"), "{refused}");
    store.record(&operation, json!([{"kind":"binding", "key":"modern", "slot":"office", "role":"clerk", "identity":modern()}])).await.expect("distinct pair may bind");
    let duplicate = store.record(&operation, json!([{"kind":"binding", "key":"same-pair", "slot":"office", "role":"clerk", "identity":{"kind":"person", "key":"dept:boss", "label":"another label", "entity_id":uuid::Uuid::new_v4().to_string()}}])).await.expect_err("metadata does not create another identity");
    assert!(duplicate.contains("identity_already_bound"), "{duplicate}");
    for pair in [legacy(), modern()] {
        let list = store
            .call(OFFICE, "operation.list", json!({"identity":pair}))
            .await
            .expect("list pair");
        assert!(
            list["headers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|header| header["operation_id"] == operation),
            "{list}"
        );
    }
    store
        .assert_legacy_unchanged(&operation, &payload, &digest)
        .await;
}

#[tokio::test]
async fn typed_append_after_retyping_keeps_legacy_and_modern_pairs_distinct() {
    let store = Store::new().await;
    store.publish_and_approve().await;
    let (operation, payload, digest) = store.opened_with_legacy().await;
    store.record(&operation, json!([{"kind":"typing", "key":"type", "type":"review", "version":1, "type_namespace":TYPES}])).await.expect("typing");
    store
        .record(
            &operation,
            json!([{"kind":"binding", "key":"modern", "slot":"office", "identity":modern()}]),
        )
        .await
        .expect("typed append must not collide with earlier legacy pair");
    let duplicate = store.record(&operation, json!([{"kind":"binding", "key":"same-pair", "slot":"office", "identity":{"kind":"person", "key":"dept:boss", "label":"different"}}])).await.expect_err("same kind and key remains a duplicate");
    assert!(duplicate.contains("identity_already_bound"), "{duplicate}");
    let frontier = store
        .call(OFFICE, "operation.frontier", json!({"operation":operation}))
        .await
        .expect("typed frontier");
    let issue = frontier["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["step"] == "issue")
        .expect("issue step");
    let units = issue["units"].as_array().expect("repeating units");
    assert_eq!(units.len(), 2, "{frontier}");
    assert!(
        units
            .iter()
            .any(|unit| unit["identity"]["kind"] == "person:dept"
                && unit["identity"]["key"] == "boss"),
        "{frontier}"
    );
    assert!(
        units
            .iter()
            .any(|unit| unit["identity"]["kind"] == "person"
                && unit["identity"]["key"] == "dept:boss"),
        "{frontier}"
    );
    store
        .assert_legacy_unchanged(&operation, &payload, &digest)
        .await;
}

#[tokio::test]
async fn typed_document_issuer_does_not_match_the_other_colon_pair() {
    let store = Store::new().await;
    store.publish_and_approve().await;
    let (operation, payload, digest) = store.opened_with_legacy().await;
    store.record(&operation, json!([{"kind":"typing", "key":"type", "type":"review", "version":1, "type_namespace":TYPES}])).await.expect("typing");
    store.record(&operation, json!([{"kind":"document", "key":"certificate", "document_type":"certificate", "reference":"copy", "digest":format!("sha256:{}", "4".repeat(64)), "issued_by":modern()}])).await.expect("document");
    let before = store
        .call(OFFICE, "operation.frontier", json!({"operation":operation}))
        .await
        .expect("frontier");
    let missing = before["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "document_missing" && item["document_type"] == "certificate")
        .expect("wrong pair does not issue the document");
    assert_eq!(missing["unattested"][0]["issued_by"], modern(), "{before}");
    store
        .record(
            &operation,
            json!([{"kind":"binding", "key":"modern", "slot":"office", "identity":modern()}]),
        )
        .await
        .expect("bind actual issuer");
    let after = store
        .call(OFFICE, "operation.frontier", json!({"operation":operation}))
        .await
        .expect("frontier");
    assert!(
        after["items"].as_array().unwrap().iter().all(
            |item| item["kind"] != "document_missing" || item["document_type"] != "certificate"
        ),
        "{after}"
    );
    store
        .assert_legacy_unchanged(&operation, &payload, &digest)
        .await;
}

#[tokio::test]
async fn stored_observation_subject_and_producer_use_pairs_and_ignore_legacy_metadata() {
    let store = Store::new().await;
    store.publish_and_approve().await;
    let legacy_metadata = json!({"kind":"person:dept", "key":"boss", "label":"renamed",
        "entity_id":uuid::Uuid::new_v4().to_string()});
    // Each case stores one observation carrying both identity and by. The first isolates
    // subject comparison, the second producer comparison, and the last proves metadata is ignored.
    for (subject, by, expected_held) in [
        (legacy_metadata.clone(), modern(), false),
        (modern(), legacy_metadata.clone(), false),
        (legacy_metadata.clone(), legacy_metadata.clone(), true),
    ] {
        let (operation, legacy_payload, legacy_digest) = store.opened_with_legacy().await;
        store.record(&operation, json!([{"kind":"typing", "key":"type", "type":"review", "version":1, "type_namespace":TYPES}])).await.expect("typing");
        store
            .record(
                &operation,
                json!([{"kind":"binding", "key":"modern", "slot":"office", "identity":modern()}]),
            )
            .await
            .expect("bind distinct pair");
        let observation = store.seed_observation(&operation, subject, by).await;
        let frontier = store
            .call(OFFICE, "operation.frontier", json!({"operation":operation}))
            .await
            .expect("frontier");
        let held: Vec<_> = frontier["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["step"] == "issue" && item.get("held_by").is_some())
            .collect();
        if expected_held {
            assert_eq!(held.len(), 1, "{frontier}");
            assert_eq!(held[0]["identity"]["kind"], "person:dept", "{frontier}");
            assert_eq!(held[0]["identity"]["key"], "boss", "{frontier}");
        } else {
            assert!(
                held.is_empty(),
                "colliding but distinct subject and producer must not match: {frontier}"
            );
        }
        let export = store
            .call(
                OFFICE,
                "operation.export_records",
                json!({"ids":[operation]}),
            )
            .await
            .expect("export");
        let stored = export["operations"][0]["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["caller_key"] == "legacy-observation")
            .expect("stored observation");
        assert_eq!(stored["payload"], observation, "{export}");
        store
            .assert_legacy_unchanged(&operation, &legacy_payload, &legacy_digest)
            .await;
    }
}

fn legacy() -> Value {
    json!({"kind":"person:dept", "key":"boss", "label":"old"})
}
fn modern() -> Value {
    json!({"kind":"person", "key":"dept:boss", "label":"new"})
}

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
}

impl Store {
    async fn new() -> Self {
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
        .expect("memory store");
        let mut builder = VerbRegistryBuilder::new();
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).expect("packs");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("schema");
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self { registry, runtime };
        for namespace in [TYPES, OFFICE] {
            store
                .call(
                    namespace,
                    "forms.load",
                    json!({"document": {
                        "form_id":"PAIR-TERMS", "revision":"1", "title":"Pair terms",
                        "source":{"url":"https://forms.example/pair.pdf", "sha256":"1".repeat(64)},
                "terms":{"kinds":["person"], "roles":["clerk"]}
                    }}),
                )
                .await
                .expect("terms");
        }
        store
    }

    async fn call(&self, namespace: &str, verb: &str, mut args: Value) -> Result<Value, String> {
        args["namespace"] = json!(namespace);
        self.registry
            .dispatch_with_identity(verb, args, Some(caller(namespace)))
            .await
            .map_err(|e| e.to_string())
    }

    async fn publish_and_approve(&self) {
        for document in [
            json!({"form_id":"CERT", "revision":"1", "title":"Certificate",
                "source":{"url":"https://forms.example/cert.pdf", "sha256":"2".repeat(64)},
                "document_type":{"id":"certificate", "name":"Certificate", "origin":"third_party", "issuer_class":"court"}}),
            json!({"form_id":"APP", "revision":"1", "title":"Application",
                "source":{"url":"https://forms.example/app.pdf", "sha256":"3".repeat(64)},
                "document_type":{"id":"application", "name":"Application", "origin":"applicant"},
                "items":[{"label":"Certificate", "page":1, "order":1, "item_kind":"attachment", "relation":"requires", "filled_by":"applicant", "document_type":"certificate", "necessity":"required"}]}),
        ] {
            self.call(TYPES, "forms.load", json!({"document":document}))
                .await
                .expect("document type");
        }
        self.call(
            TYPES,
            "operation.define",
            json!({"document":{"operation_types":[{
                "id":"review", "version":1,
            "slots":[{"name":"office", "kind":"person", "role":"clerk", "repeats":true, "issuer_classes":["court"]}],
                "steps":[{"name":"issue", "by":"office", "quantifier":"all_of", "document_type":"application", "outcome":true}],
                "status_words":["flagged"],
                "rules":[{"step":"issue", "action":"hold", "owner":"reviewer",
                    "when":[[{"observation":{"word":"flagged", "slot":"office", "by":"office"}}]]}],
                "approvers":{"slot:office":["auditor"], "outcome":["auditor"]}
            }]}}),
        )
        .await
        .expect("publish review");
        self.call(
            OFFICE,
            "operation.define",
            json!({"document":{"approver_list":{"version":1,
            "approvers":[{"actor":"clerk", "roles":["auditor"]}]}}}),
        )
        .await
        .expect("approver list");
        let contract = self
            .call(
                OFFICE,
                "operation.contract",
                json!({"type":"review", "version":1, "type_namespace":TYPES}),
            )
            .await
            .expect("contract");
        for part in contract["parts"].as_array().expect("parts") {
            self.call(
                OFFICE,
                "operation.approve",
                json!({"type":"review", "version":1, "type_namespace":TYPES,
                "part":part["part"], "part_digest":part["digest"], "role":"auditor"}),
            )
            .await
            .expect("approval");
        }
    }

    async fn opened_with_legacy(&self) -> (String, Value, String) {
        let opened = self
            .call(OFFICE, "operation.open", json!({"observed_at":START}))
            .await
            .expect("open");
        let operation = opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned();
        // This row models data written before colon-bearing kinds were refused at admission.
        let payload =
            json!({"kind":"binding", "slot":"office", "role":"clerk", "identity":legacy()});
        let envelope = json!({"payload":payload, "observed_at_us":START_US});
        let digest = format!(
            "blake3:{}",
            blake3::hash(
                &khive_types::canonical_json_bytes(&envelope).expect("canonical envelope")
            )
            .to_hex()
        );
        let bytes = khive_types::canonical_json_bytes(&payload).expect("canonical payload");
        let mut writer = self.runtime.sql().writer().await.expect("writer");
        writer.execute(SqlStatement::new("INSERT INTO operation_records (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) VALUES (?1, 1, ?2, 'binding', 'legacy', ?3, ?4, ?5, ?5)", vec![SqlValue::Text(operation.clone()), SqlValue::Text(OFFICE.into()), SqlValue::Text(digest.clone()), SqlValue::Blob(bytes), SqlValue::Integer(START_US)])).await.expect("seed legacy binding");
        drop(writer);
        (operation, payload, digest)
    }

    async fn record(&self, operation: &str, items: Value) -> Result<Value, String> {
        self.call(
            OFFICE,
            "operation.record",
            json!({"operation":operation, "items":items}),
        )
        .await
    }

    async fn seed_observation(&self, operation: &str, subject: Value, by: Value) -> Value {
        // Legacy payloads can contain a colon-bearing kind in either observation member.
        let payload = json!({"kind":"observation", "word":"flagged", "producer":"historical",
            "identity":subject, "by":by});
        let envelope = json!({"payload":payload, "observed_at_us":START_US});
        let digest = format!(
            "blake3:{}",
            blake3::hash(
                &khive_types::canonical_json_bytes(&envelope).expect("canonical envelope")
            )
            .to_hex()
        );
        let bytes = khive_types::canonical_json_bytes(&payload).expect("canonical observation");
        let mut writer = self.runtime.sql().writer().await.expect("writer");
        writer.execute(SqlStatement::new("INSERT INTO operation_records (operation_id, sequence, namespace, kind, caller_key, payload_digest, payload_bytes, observed_at_us, recorded_at_us) VALUES (?1, (SELECT COALESCE(MAX(sequence), 0) + 1 FROM operation_records WHERE operation_id = ?1), ?2, 'observation', 'legacy-observation', ?3, ?4, ?5, ?5)", vec![SqlValue::Text(operation.to_owned()), SqlValue::Text(OFFICE.into()), SqlValue::Text(digest), SqlValue::Blob(bytes), SqlValue::Integer(START_US)])).await.expect("seed legacy observation");
        drop(writer);
        payload
    }

    async fn assert_legacy_unchanged(&self, operation: &str, payload: &Value, digest: &str) {
        let export = self
            .call(
                OFFICE,
                "operation.export_records",
                json!({"ids":[operation]}),
            )
            .await
            .expect("export records");
        let held = &export["operations"][0]["records"][0];
        assert_eq!(&held["payload"], payload, "{export}");
        assert_eq!(held["payload_digest"], digest, "{export}");
        let mut reader = self.runtime.sql().reader().await.expect("reader");
        let row = reader.query_row(SqlStatement::new(
            "SELECT payload_bytes, payload_digest FROM operation_records WHERE operation_id = ?1 AND sequence = 1",
            vec![SqlValue::Text(operation.to_owned())],
        )).await.expect("query").expect("legacy row");
        let Some(SqlValue::Blob(bytes)) = row.get("payload_bytes") else {
            panic!("legacy bytes are absent")
        };
        assert_eq!(
            bytes,
            &khive_types::canonical_json_bytes(payload).expect("canonical payload")
        );
        assert_eq!(row.text("payload_digest").expect("digest"), digest);
    }
}
