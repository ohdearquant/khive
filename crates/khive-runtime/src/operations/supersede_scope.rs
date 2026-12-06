use khive_storage::{Note, SqlAccess, SqlStatement, SqlValue, StorageError, StorageResult};
use uuid::Uuid;

use super::{KhiveRuntime, NamespaceToken, RuntimeError};
use crate::atomic_runner::{
    apply_plan_preserving_storage, run_atomic_unit, run_prepared_atomic_unit, AtomicOpFailure,
    AtomicOpPlan, AtomicRunOutcome, PreparedAtomicError, PreparedAtomicOp, PreparedAtomicOutcome,
};

const STORED_SUPERSEDE_TEXT: &str = "CASE WHEN json_valid(properties) THEN
         CASE WHEN json_type(properties, '$.supersedes') = 'text'
              THEN json_extract(properties, '$.supersedes') END
     END";

fn stored_reference(note: &Note) -> Option<&str> {
    note.properties.as_ref()?.get("supersedes")?.as_str()
}

/// Recheck the exact reference as well as the version when the carrier is restored.
pub(super) fn restore_memory_preimage(note: &Note, params: &mut Vec<SqlValue>) -> String {
    if note.kind != "memory" {
        return String::new();
    }
    params.push(SqlValue::Integer(note.version));
    let version = params.len();
    params.push(SqlValue::from_opt_text(stored_reference(note)));
    format!(
        " AND version=?{version} AND {STORED_SUPERSEDE_TEXT} IS ?{}",
        params.len()
    )
}

/// Match recall's full IDs and literal lowercase prefixes. Prefixes compare
/// with stored dashed UUIDs without normalizing their spelling.
fn prepare_check(token: &NamespaceToken, note: &Note) -> Option<(SqlStatement, &'static str)> {
    if note.kind != "memory" {
        return None;
    }
    let reference = stored_reference(note)?;
    let (target, mut params, description) = if let Ok(id) = reference.parse::<Uuid>() {
        (
            "target.id = ?",
            vec![SqlValue::Text(id.to_string())],
            "the stored supersedes UUID names",
        )
    } else if (8..=36).contains(&reference.len())
        && reference
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f' | b'-'))
    {
        let (prefix, last_byte) = reference.split_at(reference.len() - 1);
        // The UTF-8 bytes here are ASCII. Incrementing the last one gives
        // the exclusive upper bound in the UUID index's BINARY order.
        let end = format!("{prefix}{}", char::from(last_byte.as_bytes()[0] + 1));
        (
            "target.id >= ? AND target.id < ?",
            vec![SqlValue::Text(reference.to_owned()), SqlValue::Text(end)],
            "the stored supersedes prefix can name",
        )
    } else {
        return None;
    };

    let allowed: Vec<_> =
        KhiveRuntime::supersede_allowed_target_namespaces(token, &note.namespace).collect();
    params.extend([
        SqlValue::Json(serde_json::json!(allowed)),
        SqlValue::Text(note.id.to_string()),
        SqlValue::Text(note.namespace.clone()),
        SqlValue::Integer(note.version),
        SqlValue::Text(reference.to_owned()),
    ]);
    // The policy depends only on the target namespace. Read at most the
    // first refused match, including soft-deleted targets. Check the
    // carrier's reference and version here and at the UPDATE so a stale
    // snapshot cannot supply the reference for a refusal or a restore.
    let statement = SqlStatement::new(
        format!(
            "SELECT target.namespace FROM notes AS target
             WHERE target.kind = 'memory' AND {target}
               AND target.namespace NOT IN (SELECT value FROM json_each(?))
               AND EXISTS (
                   SELECT 1 FROM notes AS carrier
                   WHERE carrier.id = ? AND carrier.namespace = ?
                     AND carrier.kind = 'memory' AND carrier.version = ?
                     AND {STORED_SUPERSEDE_TEXT} IS ?
                     AND carrier.deleted_at IS NOT NULL
               )
             ORDER BY target.id LIMIT 1"
        ),
        params,
    )
    .labelled("note-restore-supersede-scope");
    Some((statement, description))
}

pub(super) enum NoteRestoreRefusal {
    Apply(AtomicOpFailure),
    Supersede(RuntimeError),
}

// Retain only genuine storage causes until the transaction owner confirms rollback.
type CheckedNoteRestoreFailure = (NoteRestoreRefusal, Option<AtomicOpFailure>);

pub(super) async fn apply_note_restore(
    access: &dyn SqlAccess,
    token: &NamespaceToken,
    note: &Note,
    plan: AtomicOpPlan,
) -> StorageResult<PreparedAtomicOutcome<(), NoteRestoreRefusal>> {
    let Some((statement, description)) = prepare_check(token, note) else {
        return run_atomic_unit(access, vec![plan])
            .await
            .map(|outcome| match outcome {
                AtomicRunOutcome::Committed { post_commit } => PreparedAtomicOutcome::Committed {
                    value: (),
                    post_commit,
                },
                AtomicRunOutcome::RolledBack { failure, .. } => {
                    PreparedAtomicOutcome::RolledBack(NoteRestoreRefusal::Apply(failure))
                }
            })
            .map_err(|error| error.0);
    };
    let token = token.clone();
    let namespace = note.namespace.clone();
    let operation: PreparedAtomicOp<(), CheckedNoteRestoreFailure> = Box::new(move |writer| {
        Box::pin(async move {
            match writer.query_scalar(statement).await? {
                Some(SqlValue::Text(target_namespace)) => {
                    let found = KhiveRuntime::supersede_target_namespace_refusal(
                        &token,
                        &namespace,
                        &target_namespace,
                    )
                    .ok_or_else(|| {
                        StorageError::Internal(
                            "note restore namespace scope check disagreed with the writer query"
                                .into(),
                        )
                    })?;
                    let error = RuntimeError::InvalidInput(format!(
                        "restore: the memory row {description} {found}; a supersede may name \
                         only a memory row in the stored note namespace {namespace}, in the shared \
                         namespace local, or in a namespace the caller owns, as memory.apply_batch requires"
                    ));
                    return Err(PreparedAtomicError::Refused {
                        failure: (NoteRestoreRefusal::Supersede(error), None),
                        message: "note restore supersede namespace refused".into(),
                    });
                }
                None => {}
                Some(_) => {
                    return Err(StorageError::Internal(
                        "invalid namespace in note restore scope check".into(),
                    )
                    .into());
                }
            }
            let applied = apply_plan_preserving_storage(writer, &plan, false)
                .await
                .map_err(|failure| {
                    let (failure, storage_failure) = match failure {
                        crate::atomic_runner::PlanExecutionFailure::Operation(failure) => {
                            (failure, None)
                        }
                        crate::atomic_runner::PlanExecutionFailure::Storage {
                            statement_label,
                            source,
                        } => {
                            let failure = AtomicOpFailure::SqlError {
                                statement_label,
                                message: source.to_string(),
                            };
                            (failure.clone(), Some(failure))
                        }
                    };
                    PreparedAtomicError::Refused {
                        failure: (NoteRestoreRefusal::Apply(failure), storage_failure),
                        message: "note restore plan refused".into(),
                    }
                })?;
            Ok(((), applied.effect.into_iter().collect()))
        })
    });
    match run_prepared_atomic_unit(access, operation).await? {
        PreparedAtomicOutcome::Committed { value, post_commit } => {
            Ok(PreparedAtomicOutcome::Committed { value, post_commit })
        }
        PreparedAtomicOutcome::RolledBack((refusal, storage_failure)) => {
            if let Some(failure) = storage_failure {
                tracing::warn!(failed_op_index = 0, failure = ?failure, "atomic unit rolled back");
            }
            Ok(PreparedAtomicOutcome::RolledBack(refusal))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Namespace;
    use serde_json::json;

    #[test]
    fn supersede_scope_distinguishes_ownership_and_read_visibility() {
        let namespace = Namespace::parse("journal").unwrap();
        let visible = Namespace::parse("library").unwrap();
        let owned = Namespace::parse("archive").unwrap();
        let runtime = KhiveRuntime::memory().unwrap();
        let token = runtime
            .authorize_with_visibility(namespace.clone(), vec![visible])
            .unwrap()
            .with_owned_namespaces(vec![owned]);

        let allowed: Vec<_> =
            KhiveRuntime::supersede_allowed_target_namespaces(&token, namespace.as_str()).collect();
        assert_eq!(allowed, ["journal", "local", "archive"]);
        let message = |target_namespace| {
            KhiveRuntime::supersede_target_namespace_refusal(
                &token,
                namespace.as_str(),
                target_namespace,
            )
            .expect("fixture target is outside the allowed scope")
        };
        assert!(message("library").contains("is in namespace library"));
        let hidden = message("unlisted");
        assert!(hidden.contains("a namespace the caller cannot read"));
        assert!(!hidden.contains("unlisted"));
    }

    #[tokio::test]
    async fn same_namespace_restore_preserves_stored_supersedes_references() {
        let runtime = KhiveRuntime::memory().unwrap();
        let token = runtime
            .authorize(Namespace::parse("journal").unwrap())
            .unwrap();
        let prior = runtime
            .create_note(
                &token,
                "memory",
                None,
                "Earlier journal entry.",
                None,
                None,
                vec![],
            )
            .await
            .unwrap();
        let prior_id = prior.id.to_string();
        assert!(runtime.delete_note(&token, prior.id, false).await.unwrap());

        for reference in [
            prior_id.clone(),
            prior_id[..8].to_owned(),
            Uuid::nil().to_string(),
        ] {
            let properties = json!({"supersedes": reference});
            let note = runtime
                .create_note(
                    &token,
                    "memory",
                    None,
                    "Later journal entry.",
                    None,
                    None,
                    vec![],
                )
                .await
                .unwrap();
            // Creation refuses these targets; seed them as stored legacy values.
            runtime
                .sql()
                .writer()
                .await
                .unwrap()
                .execute(SqlStatement::new(
                    "UPDATE notes SET properties=?1 WHERE id=?2",
                    vec![
                        SqlValue::Text(properties.to_string()),
                        SqlValue::Text(note.id.to_string()),
                    ],
                ))
                .await
                .unwrap();
            assert!(runtime.delete_note(&token, note.id, false).await.unwrap());

            let (restored, changed) = runtime
                .restore_note(&token, note.id)
                .await
                .unwrap()
                .unwrap();
            assert!(changed);
            assert_eq!(restored.properties, Some(properties));
            assert!(restored.deleted_at.is_none());
        }
        assert!(runtime
            .notes(&token)
            .unwrap()
            .get_note(prior.id)
            .await
            .unwrap()
            .is_none());
    }

    /// Store `properties.supersedes` on a tombstoned memory, as a row written
    /// before the stored reference was checked.
    async fn store_supersedes_reference(
        runtime: &KhiveRuntime,
        note_id: Uuid,
        reference: &str,
    ) -> u64 {
        let statement = SqlStatement::new(
            "UPDATE notes SET properties=json_set(COALESCE(properties, '{}'), '$.supersedes', ?1) \
             WHERE id=?2 AND kind='memory' AND deleted_at IS NOT NULL",
            vec![
                SqlValue::Text(reference.to_owned()),
                SqlValue::Text(note_id.to_string()),
            ],
        )
        .labelled("test-store-supersedes-reference");
        let result = runtime
            .sql()
            .atomic_unit(Box::new(move |writer| {
                Box::pin(async move {
                    let affected = writer.execute(statement).await?;
                    Ok(Box::new(affected) as Box<dyn std::any::Any + Send>)
                })
            }))
            .await
            .unwrap();
        *result.downcast::<u64>().unwrap()
    }

    #[tokio::test]
    async fn restore_refuses_stored_supersedes_reference_onto_foreign_memory() {
        let runtime = KhiveRuntime::memory().unwrap();
        let other = Namespace::parse("other").unwrap();
        let other_token = runtime.authorize(other.clone()).unwrap();
        let token = runtime
            .authorize_with_visibility(Namespace::local(), vec![other])
            .unwrap();
        let mut targets = Vec::new();
        for text in ["Foreign entry.", "Deleted foreign entry."] {
            let target = runtime
                .create_note(&other_token, "memory", None, text, None, None, vec![])
                .await
                .unwrap();
            targets.push(target.id);
        }
        let (live_target, deleted_target) = (targets[0], targets[1]);
        assert!(runtime
            .delete_note(&other_token, deleted_target, false)
            .await
            .unwrap());

        let refusal = |reference: &str| {
            format!(
                "restore: the memory row {reference} is in namespace other; a supersede may name \
                 only a memory row in the stored note namespace local, in the shared namespace \
                 local, or in a namespace the caller owns, as memory.apply_batch requires"
            )
        };
        for (target, prefix) in [
            (live_target, false),
            (live_target, true),
            (deleted_target, false),
            (deleted_target, true),
        ] {
            let full = target.to_string();
            let (reference, expected) = if prefix {
                (
                    full[..8].to_owned(),
                    refusal("the stored supersedes prefix can name"),
                )
            } else {
                (full, refusal("the stored supersedes UUID names"))
            };
            let carrier = runtime
                .create_note(&token, "memory", None, "Later entry.", None, None, vec![])
                .await
                .unwrap();
            assert!(runtime
                .delete_note(&token, carrier.id, false)
                .await
                .unwrap());
            assert_eq!(
                store_supersedes_reference(&runtime, carrier.id, &reference).await,
                1
            );
            let before = runtime
                .get_note_including_deleted(&token, carrier.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                before
                    .properties
                    .as_ref()
                    .and_then(|properties| properties.get("supersedes")),
                Some(&json!(reference))
            );

            match runtime.restore_note(&token, carrier.id).await {
                Err(RuntimeError::InvalidInput(message)) => assert_eq!(message, expected),
                Ok(Some((_, true))) => panic!("restore_note_supersedes_foreign_target_admitted"),
                other => panic!("fixture did not reach the supersede target refusal: {other:?}"),
            }
            let after = runtime
                .get_note_including_deleted(&token, carrier.id)
                .await
                .unwrap()
                .expect("refused restore must preserve the tombstone row");
            assert!(after.deleted_at.is_some());
            assert_eq!(after.properties, before.properties);
            assert_eq!(after.version, before.version);
        }
    }
}
