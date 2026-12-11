//! Places for the selected history of an operation opened without a type.
//!
//! Forms and source order are read as the caller in the operation namespace.
use super::forms_reads::field_lines;
use super::*;
use crate::resolve::{resolve_bindings, BoundSlot};

#[derive(Clone, Copy)]
pub(super) struct UntypedPlacesContext<'a> {
    pub(super) params: &'a Params,
    pub(super) namespace: &'a str,
    pub(super) records: &'a [Applied],
    pub(super) explicit_forms: &'a [String],
    pub(super) known_forms: &'a BTreeSet<String>,
    pub(super) registry: &'a VerbRegistry,
    pub(super) token: &'a NamespaceToken,
}

impl OperationPack {
    /// Populate item and group copies consistently; return the order and current forms read.
    pub(super) async fn untyped_places(
        &self,
        context: &UntypedPlacesContext<'_>,
        view: &mut Value,
    ) -> Result<(Value, Vec<Value>), RuntimeError> {
        let sought = sought_fields(view)?;
        let (places, order, revisions) = self.collect_untyped_places(context, sought).await?;
        if let Some(items) = view["items"].as_array_mut() {
            for item in items {
                add_places(item, &places);
            }
        }
        if let Some(groups) = view["groups"].as_array_mut() {
            for group in groups {
                if let Some(items) = group["items"].as_array_mut() {
                    for item in items {
                        add_places(item, &places);
                    }
                }
            }
        }
        Ok((order, revisions))
    }

    async fn collect_untyped_places(
        &self,
        context: &UntypedPlacesContext<'_>,
        sought: BTreeSet<(String, Option<String>)>,
    ) -> Result<(Places, Value, Vec<Value>), RuntimeError> {
        let UntypedPlacesContext {
            params,
            namespace,
            records,
            explicit_forms,
            known_forms,
            registry,
            token,
        } = *context;
        if sought.is_empty() {
            return Ok((Places::new(), Value::Null, Vec::new()));
        }
        let mut reader = self.sql.reader().await?;
        let rows = reader
            .query_all(query_stmt(
                Query::SourceOrderNewest,
                self.dialect(),
                vec![text(namespace)],
            ))
            .await?;
        drop(reader);
        let (order, order_view) = match rows.first() {
            Some(row) => {
                let held = col_text(row, "digest")?;
                let bytes = col_bytes(row, "order_bytes")?;
                if digest(&bytes) != held {
                    return Err(corrupt(format!(
                        "source_order v{} does not match its digest",
                        col_i64(row, "version")?
                    ))
                    .into());
                }
                let order: SourceOrder = serde_json::from_slice(&bytes)
                    .map_err(|e| RuntimeError::Internal(format!("source order: {e}")))?;
                let view = json!({
                    "namespace": namespace,
                    "version": order.version,
                    "digest": held,
                });
                (order.places, view)
            }
            None => (Vec::new(), Value::Null),
        };

        // Untyped forms and source order live in the operation namespace.
        let forms_namespace = namespace;
        let named_forms = forms_named(records);
        // Each sought field's lines, and the fields it narrows up the chain, nearest first,
        // each with its lines. The forms pack refuses a cycle of narrows; the walk also stops
        // at a field it has seen.
        let mut stated: HashMap<String, Vec<Value>> = HashMap::new();
        let mut broader: HashMap<String, Option<String>> = HashMap::new();
        let mut parents: HashMap<String, Vec<String>> = HashMap::new();
        for field in sought.iter().map(|(field, _)| field) {
            if parents.contains_key(field) {
                continue;
            }
            let mut chain: Vec<String> = Vec::new();
            let mut at = field.clone();
            loop {
                if let Entry::Vacant(entry) = broader.entry(at.clone()) {
                    let resolved = super::untyped_frontier::resolve_field(
                        registry,
                        token,
                        forms_namespace,
                        &at,
                    )
                    .await?;
                    let reply = match resolved {
                        Some((id, _)) => field_lines(registry, token, forms_namespace, &id).await?,
                        None => Value::Null,
                    };
                    validate_field_reply(&at, &reply)?;
                    entry.insert(
                        reply["broader"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .next(),
                    );
                    // A line on a form its type's documents do not name is not a place
                    // (A15.3).
                    let lines = reply["stated_by"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|row| {
                            row["document_type"]
                                .as_str()
                                .zip(row["form"].as_str())
                                .is_none_or(|(document_type, form)| {
                                    reads_form(&named_forms, document_type, form)
                                        || explicit_forms.iter().any(|named| named == form)
                                })
                        })
                        .collect();
                    stated.insert(at.clone(), lines);
                }
                match broader.get(&at).cloned().flatten() {
                    Some(up) if up != *field && !chain.contains(&up) => {
                        chain.push(up.clone());
                        at = up;
                    }
                    _ => break,
                }
            }
            parents.insert(field.clone(), chain);
        }

        // Consult the current revision of every candidate form, even when that revision
        // dropped the sought line. Choosing the newest *stating* line would resurrect it.
        // Reuse forms.subjects' stored-creation-time selector and its exact subject reply.
        let forms: BTreeSet<String> = stated
            .values()
            .flatten()
            .filter_map(|row| row["form"].as_str().map(str::to_owned))
            .collect();
        enforce_form_budget(params, known_forms, &forms)?;
        let mut current = BTreeMap::new();
        for form in forms {
            let declared = forms_read(
                registry,
                token,
                "forms.subjects",
                json!({ "form": form, "namespace": forms_namespace }),
            )
            .await?;
            if declared["form"]["form_id"].as_str() != Some(form.as_str())
                || !declared["form"]
                    .get("revision")
                    .is_some_and(|revision| revision.is_string() || revision.is_null())
                || !declared["subjects"].is_array()
            {
                return Err(RuntimeError::Internal(format!(
                    "forms.subjects returned a malformed current revision for {form} in {forms_namespace}"
                )));
            }
            current.insert(form, declared);
        }
        for lines in stated.values_mut() {
            lines.retain(|row| {
                row["form"]
                    .as_str()
                    .and_then(|form| current.get(form))
                    .is_some_and(|declared| row.get("revision") == declared["form"].get("revision"))
            });
        }

        // Which slot each subject of each current form revision fills. Keep every lookup
        // in form_revisions, including a current revision that contributes no place.
        let terms = if current.is_empty() {
            Terms::default()
        } else {
            super::untyped_frontier::checked_terms(
                &forms_read(
                    registry,
                    token,
                    "forms.terms",
                    json!({ "namespace": forms_namespace }),
                )
                .await?,
            )?
        };
        let bindings: Vec<BoundSlot> = records
            .iter()
            .filter_map(|record| match &record.payload {
                Payload::Binding {
                    slot,
                    identity,
                    role: Some(role),
                    qualifier,
                } => Some(BoundSlot {
                    slot: slot.clone(),
                    kind: identity.kind.clone(),
                    role: role.clone(),
                    qualifier: qualifier.clone(),
                }),
                _ => None,
            })
            .collect();
        let mut slot_of: HashMap<String, HashMap<String, Option<String>>> = HashMap::new();
        for (form, declared) in &current {
            let views = declared["subjects"].as_array().ok_or_else(|| {
                RuntimeError::Internal(format!("forms.subjects of {form} gave no subjects list"))
            })?;
            let subjects = super::untyped_frontier::checked_subjects(form, views)?;
            let resolution = resolve_bindings(&bindings, &terms, &subjects);
            let slots = resolution
                .subjects
                .iter()
                .filter_map(|view| {
                    Some((
                        fold(view["subject"].as_str()?),
                        view["slot"].as_str().map(str::to_owned),
                    ))
                })
                .collect();
            slot_of.insert(form.clone(), slots);
        }

        // A line answers a requirement about the operation whoever it is about, and a
        // requirement about a slot when its subject fills that slot.
        let fills = |row: &Value, slot: &Option<String>| -> bool {
            let Some(slot) = slot else {
                return true;
            };
            let (Some(form), Some(subject)) = (row["form"].as_str(), row["subject"].as_str())
            else {
                return false;
            };
            slot_of
                .get(form)
                .and_then(|slots| slots.get(&fold(subject)))
                .is_some_and(|filled| filled.as_deref() == Some(slot.as_str()))
        };
        // The source order's places first, in its order, then the rest by name.
        let rank = |document_type: &str| -> (usize, String) {
            (
                order
                    .iter()
                    .position(|place| place == document_type)
                    .unwrap_or(order.len()),
                document_type.to_owned(),
            )
        };
        let line = |row: &Value| json!({"form": row["form"], "revision": row["revision"], "subject": row["subject"]});
        let mut places = Places::new();
        for (field, slot) in sought {
            let mut by_place: BTreeMap<(usize, String), (bool, Vec<Value>)> = BTreeMap::new();
            for row in stated.get(&field).into_iter().flatten() {
                let Some(document_type) = row["document_type"].as_str() else {
                    continue;
                };
                if !fills(row, &slot) {
                    continue;
                }
                by_place
                    .entry(rank(document_type))
                    .or_insert_with(|| (row["system"].as_bool() == Some(true), Vec::new()))
                    .1
                    .push(line(row));
            }
            let found_places = by_place
                .into_iter()
                .map(|((_, document_type), (system, lines))| {
                    json!({"document_type": document_type, "system": system, "lines": lines})
                })
                .collect();
            // The nearest broader field first, then the next one up; within one, the source
            // order's places first. A depth names one field of the chain.
            let mut in_part: Vec<(usize, (usize, String), Value)> = Vec::new();
            for (depth, parent) in parents.get(&field).into_iter().flatten().enumerate() {
                for row in stated.get(parent).into_iter().flatten() {
                    let Some(document_type) = row["document_type"].as_str() else {
                        continue;
                    };
                    if !fills(row, &slot) {
                        continue;
                    }
                    let mut part = line(row);
                    part["stated"] = json!(parent);
                    part["required"] = json!(field);
                    part["document_type"] = json!(document_type);
                    part["system"] = json!(row["system"].as_bool() == Some(true));
                    in_part.push((depth, rank(document_type), part));
                }
            }
            in_part.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
            places.insert(
                (field, slot),
                Found {
                    places: found_places,
                    stated_in_part: in_part.into_iter().map(|(_, _, part)| part).collect(),
                },
            );
        }
        let read = current
            .into_iter()
            .map(|(form, declared)| json!({"form": form, "revision": declared["form"]["revision"]}))
            .collect();
        Ok((places, order_view, read))
    }
}

/// A current-revision read contributes at most one revision for each form ID.
/// Refuse before dispatching any candidate form reads beyond the shared limit.
fn enforce_form_budget(
    params: &Params,
    known: &BTreeSet<String>,
    candidates: &BTreeSet<String>,
) -> Result<(), RuntimeError> {
    let count = known.union(candidates).count();
    let limit = super::untyped_frontier::LIMIT;
    if count > limit {
        return Err(params.refused(Refusal::new(
            "untyped_frontier_too_large",
            format!("{count} form revisions consulted; the limit is {limit}"),
        )));
    }
    Ok(())
}

/// Reject malformed evaluator items rather than silently omitting their place reads.
fn sought_fields(view: &Value) -> Result<BTreeSet<(String, Option<String>)>, RuntimeError> {
    let items = view["items"]
        .as_array()
        .ok_or_else(|| RuntimeError::Internal("untyped frontier has no items list".to_owned()))?;
    let mut sought = BTreeSet::new();
    for item in items.iter().filter(|item| item["kind"] == "value_missing") {
        let alternatives = match item.get("field") {
            Some(Value::String(_)) => vec![item],
            Some(Value::Null) => item["alternatives"]
                .as_array()
                .ok_or_else(|| {
                    RuntimeError::Internal(
                        "untyped one_of value_missing has no alternatives".to_owned(),
                    )
                })?
                .iter()
                .collect(),
            _ => {
                return Err(RuntimeError::Internal(
                    "untyped value_missing has no field name".to_owned(),
                ))
            }
        };
        for alternative in alternatives {
            let field = match alternative.get("field") {
                Some(Value::String(field)) => field,
                Some(Value::Null) => continue,
                _ => {
                    return Err(RuntimeError::Internal(
                        "untyped value alternative has malformed field".to_owned(),
                    ))
                }
            };
            let slot = match alternative.get("slot") {
                Some(Value::String(slot)) => Some(slot.clone()),
                Some(Value::Null) => None,
                _ => {
                    return Err(RuntimeError::Internal(format!(
                        "untyped value_missing for {field:?} has malformed slot"
                    )))
                }
            };
            sought.insert((field.clone(), slot));
        }
    }
    Ok(sought)
}

/// A null result is the Forms read's known absent field. Every non-null reply
/// must carry complete arrays and usable provenance, including nullable fields
/// that the Forms contract permits (a form may lack a document type/subject).
fn validate_field_reply(field: &str, reply: &Value) -> Result<(), RuntimeError> {
    if reply.is_null() {
        return Ok(());
    }
    let malformed = |detail: &str| {
        RuntimeError::Internal(format!(
            "forms.neighbourhood of field {field:?} gave malformed {detail}"
        ))
    };
    let broader = reply
        .get("broader")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed("broader list"))?;
    if broader.iter().any(|value| !value.is_string()) {
        return Err(malformed("broader entry"));
    }
    let rows = reply
        .get("stated_by")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed("stated_by list"))?;
    for row in rows {
        let text_or_null = |key: &str| {
            row.get(key)
                .is_some_and(|value| value.is_string() || value.is_null())
        };
        if !row.is_object()
            || !row.get("form").is_some_and(Value::is_string)
            || !text_or_null("document_type")
            || !text_or_null("revision")
            || !text_or_null("subject")
            || !text_or_null("role")
            || !row.get("system").is_some_and(Value::is_boolean)
        {
            return Err(malformed("stated_by entry"));
        }
    }
    Ok(())
}

fn add_places(item: &mut Value, places: &Places) {
    if item["kind"] != "value_missing" {
        return;
    }
    fn add_one(item: &mut Value, places: &Places) {
        let Some(field) = item["field"].as_str() else {
            return;
        };
        let key = (field.to_owned(), item["slot"].as_str().map(str::to_owned));
        if let Some(found) = places.get(&key) {
            item["places"] = json!(found.places);
            item["stated_in_part"] = json!(found.stated_in_part);
        }
    }
    add_one(item, places);
    if let Some(alternatives) = item["alternatives"].as_array_mut() {
        for alternative in alternatives {
            add_one(alternative, places);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_attached_only_to_its_field_and_slot() {
        let mut places = Places::new();
        places.insert(("capacity".into(), Some("applicant".into())), Found {
            places: vec![json!({"document_type":"permit", "lines":[{"form":"F", "revision":"2", "subject":"applicant"}]})],
            stated_in_part: vec![json!({"stated":"broad", "required":"capacity"})],
        });
        let mut matching = json!({"kind":"value_missing", "field":"capacity", "slot":"applicant"});
        let mut other =
            json!({"kind":"value_missing", "field":"capacity", "slot":"office", "places":[]});
        add_places(&mut matching, &places);
        add_places(&mut other, &places);
        assert_eq!(matching["places"][0]["document_type"], "permit");
        assert_eq!(matching["stated_in_part"][0]["stated"], "broad");
        assert_eq!(other["places"], json!([]));
    }
    #[test]
    fn value_alternatives_keep_their_own_places_and_nullable_fields() {
        let mut item = json!({"kind":"value_missing", "field":null, "slot":null, "alternatives":[
            {"field":"first", "slot":null, "places":[], "stated_in_part":[]},
            {"field":"second", "slot":null, "places":[], "stated_in_part":[]},
            {"field":null, "slot":null, "places":[], "stated_in_part":[]}
        ]});
        let fields = sought_fields(&json!({"items":[item]})).unwrap();
        assert_eq!(
            fields,
            BTreeSet::from([("first".into(), None), ("second".into(), None)])
        );
        let places = HashMap::from([
            (
                ("first".into(), None),
                Found {
                    places: vec![json!({"document_type":"a"})],
                    stated_in_part: vec![],
                },
            ),
            (
                ("second".into(), None),
                Found {
                    places: vec![json!({"document_type":"b"})],
                    stated_in_part: vec![],
                },
            ),
        ]);
        add_places(&mut item, &places);
        assert_eq!(item["alternatives"][0]["places"][0]["document_type"], "a");
        assert_eq!(item["alternatives"][1]["places"][0]["document_type"], "b");
        assert_eq!(item["alternatives"][2]["places"], json!([]));
    }

    #[test]
    fn place_revision_budget_includes_already_read_forms() {
        let params = Params::new("operation.frontier", json!({})).unwrap();
        let known = BTreeSet::from(["already".to_owned()]);
        let at_limit: BTreeSet<String> = (0..999).map(|n| format!("F{n}")).collect();
        assert!(enforce_form_budget(&params, &known, &at_limit).is_ok());
        let mut above = at_limit;
        above.insert("one-more".to_owned());
        assert!(enforce_form_budget(&params, &known, &above)
            .unwrap_err()
            .to_string()
            .contains("untyped_frontier_too_large"));
    }

    #[test]
    fn malformed_place_sources_refuse_but_an_absent_field_and_nullable_type_are_valid() {
        assert!(validate_field_reply("f", &Value::Null).is_ok());
        let valid = json!({"broader": [], "stated_by": [{"document_type": null, "system": false,
            "form": "F", "revision": null, "subject": null, "role": null}]});
        assert!(validate_field_reply("f", &valid).is_ok());
        for bad in [
            json!({"stated_by": []}),
            json!({"broader": null, "stated_by": []}),
            json!({"broader": [1], "stated_by": []}),
            json!({"broader": []}),
            json!({"broader": [], "stated_by": [null]}),
            json!({"broader": [], "stated_by": [{"document_type": null, "system": false,
                "form": null, "revision": null, "subject": null, "role": null}]}),
            json!({"broader": [], "stated_by": [{"document_type": null, "system": "yes",
                "form": "F", "revision": null, "subject": null, "role": null}]}),
        ] {
            assert!(validate_field_reply("f", &bad).is_err(), "accepted {bad}");
        }
        assert!(sought_fields(
            &json!({"items": [{"kind":"value_missing", "field":null, "slot":null}]})
        )
        .is_err());
        assert!(sought_fields(
            &json!({"items": [{"kind":"value_missing", "field":"f", "slot":7}]})
        )
        .is_err());
        assert!(sought_fields(
            &json!({"items": [{"kind":"value_missing", "field":"f", "slot":null}]})
        )
        .is_ok());
    }

    #[tokio::test]
    async fn selected_bindings_source_order_and_parent_depth_choose_places() {
        use khive_pack_forms as _;
        use khive_pack_kg as _;
        use khive_runtime::{
            KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistryBuilder,
        };
        use khive_types::{Namespace, Pack};

        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("reader".into()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("reader".into()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        let identity = RequestIdentity {
            namespace: "local".into(),
            actor_id: Some("reader".into()),
            ..Default::default()
        };
        for (form, document_type, field) in [
            ("F-near", "near", "middle"),
            ("F-far", "far", "root"),
            ("F-exact", "exact", "child"),
        ] {
            let document = json!({
                "form_id": form, "revision": "1", "title": form,
                "source": {"url": format!("https://forms.example/{form}.pdf"), "sha256": "a".repeat(64)},
                "document_type": {"id": document_type, "name": document_type, "system": true},
                "terms": {"kinds": ["person"], "roles": ["holder"]},
                "subjects": [{"id": "holder", "kind": "person", "role": "holder"}],
                "fields": [
                    {"name": "root", "definition": "Broad reference", "value_type": "identifier"},
                    {"name": "middle", "definition": "Middle reference", "value_type": "identifier", "narrows": "root"},
                    {"name": "child", "definition": "Narrow reference", "value_type": "identifier", "narrows": "middle"}
                ],
                "items": [{"label": "Holder reference", "page": 1, "order": 1, "item_kind": "text", "relation": "states", "about": "holder", "field": field}]
            });
            registry
                .dispatch_with_identity(
                    "forms.load",
                    json!({"document": document}),
                    Some(identity.clone()),
                )
                .await
                .unwrap();
        }
        registry
            .dispatch_with_identity(
                "operation.define",
                json!({"document": {"source_order": {"version": 1, "places": ["far", "exact"]}}}),
                Some(identity),
            )
            .await
            .unwrap();
        let token = runtime
            .authorize(Namespace::parse("local").unwrap())
            .unwrap();
        let pack = OperationPack::new(runtime);
        let mut view = json!({"items": [{"kind":"value_missing", "field":"child", "slot":"holder", "places":[], "stated_in_part":[]}],
            "groups": [{"supplier":{"slot":"holder"}, "items":[{"kind":"value_missing", "field":"child", "slot":"holder", "places":[], "stated_in_part":[]}]}]});
        let records = vec![Applied {
            sequence: 1,
            observed_us: 0,
            key: "binding".into(),
            recorded_by: None,
            payload: Payload::Binding {
                slot: "holder".into(),
                identity: Identity {
                    kind: "person".into(),
                    key: "h1".into(),
                    label: None,
                    entity_id: None,
                },
                role: Some("holder".into()),
                qualifier: None,
            },
        }];
        let params = Params::new("operation.frontier", json!({})).unwrap();
        let (order, revisions) = pack
            .untyped_places(
                &UntypedPlacesContext {
                    params: &params,
                    namespace: "local",
                    records: &records,
                    explicit_forms: &[],
                    known_forms: &BTreeSet::new(),
                    registry: &registry,
                    token: &token,
                },
                &mut view,
            )
            .await
            .unwrap();
        assert_eq!(order["version"], 1);
        assert_eq!(view["items"][0]["places"][0]["document_type"], "exact");
        let parts = view["items"][0]["stated_in_part"].as_array().unwrap();
        assert_eq!(
            parts
                .iter()
                .map(|v| v["document_type"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["near", "far"]
        );
        assert_eq!(
            view["groups"][0]["items"][0]["stated_in_part"],
            view["items"][0]["stated_in_part"]
        );
        assert_eq!(revisions.len(), 3);
        let mut without_binding = json!({"items": [{"kind":"value_missing", "field":"child", "slot":"holder", "places":[], "stated_in_part":[]}], "groups":[]});
        pack.untyped_places(
            &UntypedPlacesContext {
                params: &params,
                namespace: "local",
                records: &[],
                explicit_forms: &[],
                known_forms: &BTreeSet::new(),
                registry: &registry,
                token: &token,
            },
            &mut without_binding,
        )
        .await
        .unwrap();
        assert_eq!(without_binding["items"][0]["places"], json!([]));
    }
}
