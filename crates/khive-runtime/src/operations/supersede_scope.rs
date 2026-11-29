use khive_storage::{Note, SqlAccess, SqlStatement, SqlValue, StorageError, StorageResult};
use uuid::Uuid;

use super::{KhiveRuntime, NamespaceToken, RuntimeError};
use crate::atomic_runner::{
    apply_plan, run_atomic_unit, run_prepared_atomic_unit, AtomicOpFailure, AtomicOpPlan,
    AtomicRunOutcome, PreparedAtomicError, PreparedAtomicOp, PreparedAtomicOutcome,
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
    let operation: PreparedAtomicOp<(), NoteRestoreRefusal> = Box::new(move |writer| {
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
                        failure: NoteRestoreRefusal::Supersede(error),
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
            let applied = apply_plan(writer, &plan, false).await.map_err(|failure| {
                PreparedAtomicError::Refused {
                    failure: NoteRestoreRefusal::Apply(failure),
                    message: "note restore plan refused".into(),
                }
            })?;
            Ok(((), applied.effect.into_iter().collect()))
        })
    });
    run_prepared_atomic_unit(access, operation).await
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
                    Some(properties.clone()),
                    vec![],
                )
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
}
