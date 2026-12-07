// ADR-007: the Gate is told the namespace a memory write lands in before it decides.
// memory.remember and memory.apply_batch write the caller's own namespace rather than the
// dispatch token's, and each row is stored where the Gate was told.

#[derive(Debug, Default)]
struct WriteNamespaceGate {
    told: std::sync::Mutex<Vec<(String, Option<String>)>>,
}

impl khive_runtime::Gate for WriteNamespaceGate {
    fn check(
        &self,
        req: &khive_runtime::GateRequest,
    ) -> Result<khive_runtime::GateDecision, khive_runtime::GateError> {
        self.told.lock().unwrap().push((
            req.verb.clone(),
            req.write_namespace
                .as_ref()
                .map(|namespace| namespace.as_str().to_owned()),
        ));
        Ok(khive_runtime::GateDecision::allow())
    }
}

impl WriteNamespaceGate {
    fn last_told(&self, verb: &str) -> Option<String> {
        self.told
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(told_verb, _)| told_verb == verb)
            .and_then(|(_, write)| write.clone())
    }
}

fn wn_registry(
    rt: KhiveRuntime,
    actor: Option<&str>,
    gate: Arc<WriteNamespaceGate>,
) -> khive_runtime::VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(actor.map(str::to_owned));
    builder.with_gate(gate);
    builder.register(KgPack::new(rt.clone()));
    builder.register(MemoryPack::new(
        receipt_credentials::with_receipt_credentials(rt),
    ));
    builder.build().expect("registry builds")
}

async fn wn_stored_namespace(registry: &khive_runtime::VerbRegistry, id: &str) -> String {
    let record = registry
        .dispatch("get", json!({"id": id}))
        .await
        .expect("get the stored row");
    record["namespace"]
        .as_str()
        .unwrap_or_else(|| panic!("stored row carries its namespace: {record}"))
        .to_owned()
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn remember_tells_the_gate_the_namespace_its_row_lands_in() {
    let rt = make_runtime();
    let gate = Arc::new(WriteNamespaceGate::default());
    let attributed = wn_registry(rt.clone(), Some("fixture-writer"), gate.clone());
    let anonymous = wn_registry(rt, None, gate.clone());

    let cases = [
        (
            &attributed,
            json!({"content": "gate write namespace episodic", "memory_type": "episodic"}),
            "fixture-writer",
        ),
        (
            &attributed,
            json!({"content": "gate write namespace semantic", "memory_type": "semantic"}),
            "fixture-writer",
        ),
        (
            &attributed,
            json!({"content": "gate write namespace named", "namespace": "fixture-named"}),
            "fixture-named",
        ),
        (
            &anonymous,
            json!({"content": "gate write namespace anonymous"}),
            "local",
        ),
    ];
    for (registry, params, expected) in cases {
        let stored = registry
            .dispatch("memory.remember", params.clone())
            .await
            .expect("remember");
        assert_eq!(
            gate.last_told("memory.remember").as_deref(),
            Some(expected),
            "{params}"
        );
        let id = stored["id"].as_str().expect("remember returns the id");
        assert_eq!(wn_stored_namespace(registry, id).await, expected, "{params}");
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn apply_batch_tells_the_gate_it_writes_the_callers_namespace_even_when_another_is_named() {
    let rt = make_runtime();
    let gate = Arc::new(WriteNamespaceGate::default());
    let registry = wn_registry(rt, Some("fixture-writer"), gate.clone());

    for (batch, named) in [("gate-scope-plain", None), ("gate-scope-named", Some("fixture-named"))] {
        let mut params = json!({
            "batch": batch,
            "dry_run": false,
            "rows": [{
                "action": "create",
                "content": format!("{batch} row"),
                "part": 1,
                "properties": {"who": "fixture-writer"},
            }],
        });
        if let Some(namespace) = named {
            params["namespace"] = json!(namespace);
        }
        let written = registry
            .dispatch("memory.apply_batch", params)
            .await
            .expect("apply_batch");
        assert_eq!(written["counts"]["written"], 1, "{written}");
        assert_eq!(
            gate.last_told("memory.apply_batch").as_deref(),
            Some("fixture-writer"),
            "{batch}"
        );
        let id = written["entries"][0]["new_id"]
            .as_str()
            .expect("apply_batch returns the new id");
        assert_eq!(wn_stored_namespace(&registry, id).await, "fixture-writer", "{batch}");
    }
}

/// Records the read set of every `memory.recall` the Gate is asked about.
#[derive(Debug, Default)]
struct RecallReadSetGate {
    told: std::sync::Mutex<Vec<Vec<String>>>,
}

impl khive_runtime::Gate for RecallReadSetGate {
    fn check(
        &self,
        req: &khive_runtime::GateRequest,
    ) -> Result<khive_runtime::GateDecision, khive_runtime::GateError> {
        if req.verb == "memory.recall" {
            let mut read: Vec<String> = req
                .read_set
                .iter()
                .map(|namespace| namespace.as_str().to_owned())
                .collect();
            read.sort();
            self.told.lock().unwrap().push(read);
        }
        Ok(khive_runtime::GateDecision::allow())
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn recall_naming_its_sources_tells_the_gate_the_whole_read_set() {
    let rt = make_runtime();
    let gate = Arc::new(RecallReadSetGate::default());
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("fixture-reader".to_owned()));
    builder.with_visible_namespaces(vec![khive_runtime::Namespace::parse("fixture-shared").unwrap()]);
    builder.with_gate(gate.clone());
    builder.register(KgPack::new(rt.clone()));
    builder.register(MemoryPack::new(
        receipt_credentials::with_receipt_credentials(rt),
    ));
    let registry = builder.build().expect("registry builds");

    for include_source_id in [true, false] {
        // The recall's own outcome does not matter here: the Gate decides first.
        let _ = registry
            .dispatch(
                "memory.recall",
                json!({
                    "query": "gate read set",
                    "namespace": "fixture-named",
                    "include_source_id": include_source_id,
                }),
            )
            .await;
    }
    assert_eq!(
        *gate.told.lock().unwrap(),
        vec![
            vec![
                "fixture-named".to_owned(),
                "fixture-reader".to_owned(),
                "fixture-shared".to_owned(),
                "local".to_owned(),
            ],
            // Control: without source ids the recall reads the named namespace alone.
            vec!["fixture-named".to_owned()],
        ]
    );
}
