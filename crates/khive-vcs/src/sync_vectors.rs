use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{bail, Context, Error, Result};
use khive_runtime::config::sanitize_key;
use khive_runtime::curation::entity_embedding_text;
use khive_runtime::retrieval::EntityVectorSnapshot;
use khive_runtime::{KhiveRuntime, Namespace};
use khive_storage::EntityFilter;

use super::{with_extension_suffix, PreviousTarget};

pub(super) fn open_prior(path: &Path) -> (Option<EntityVectorSnapshot>, PreviousTarget) {
    let status = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => match EntityVectorSnapshot::open(path) {
            Ok(snapshot) => return (Some(snapshot), PreviousTarget::Readable),
            Err(error) => unavailable(&error.into()),
        },
        Ok(_) => PreviousTarget::Unavailable {
            reason: "old target is not a regular file".into(),
        },
        Err(error) if error.kind() == ErrorKind::NotFound => PreviousTarget::Absent,
        Err(error) => unavailable(&error.into()),
    };
    (None, status)
}

pub(super) fn unavailable(error: &Error) -> PreviousTarget {
    PreviousTarget::Unavailable {
        reason: khive_runtime::secret_gate::bounded_masked_log_text(&format!("{error:#}")),
    }
}

pub(super) fn model_keys(runtime: &KhiveRuntime) -> Vec<(String, String)> {
    runtime
        .registered_embedding_model_names()
        .into_iter()
        .map(|name| (sanitize_key(&name), name))
        .collect()
}

pub(super) enum CarryError {
    Prior(Error),
    Stage(Error),
}

pub(super) async fn carry_verified(
    source: &mut EntityVectorSnapshot,
    stage: &KhiveRuntime,
    namespace: &str,
) -> Result<(), CarryError> {
    let write_error = CarryError::Stage;
    let token = stage
        .authorize(Namespace::parse(namespace).map_err(|error| write_error(error.into()))?)
        .map_err(|error| write_error(error.into()))?;
    let mut bindings = Vec::new();
    for (key, name) in model_keys(stage) {
        let Some(proof) = stage
            .audited_document_model(&name)
            .map_err(|error| write_error(error.into()))?
        else {
            continue;
        };
        if proof
            .is_active_in(source)
            .map_err(|error| CarryError::Prior(error.into()))?
        {
            let store = stage
                .vectors_for_model(&token, &name)
                .map_err(|error| write_error(error.into()))?;
            bindings.push((key, name, proof, store));
        }
    }
    if bindings.is_empty() {
        return Ok(());
    }

    let entities = stage
        .entities(&token)
        .map_err(|error| write_error(error.into()))?;
    let mut after = None;
    loop {
        let page = entities
            .query_entities_after(namespace, EntityFilter::default(), after, 128)
            .await
            .map_err(|error| write_error(error.into()))?;
        for (key, name, proof, store) in &bindings {
            let mut records = Vec::new();
            for entity in &page.items {
                let fingerprint = proof.fingerprint(&entity_embedding_text(entity));
                if let Some(record) = source
                    .verified_record(
                        key,
                        name,
                        proof.dimensions(),
                        namespace,
                        entity.id,
                        fingerprint,
                    )
                    .map_err(|error| CarryError::Prior(error.into()))?
                {
                    records.push(record);
                }
            }
            if records.is_empty() {
                continue;
            }
            let expected = records.len() as u64;
            let summary = store
                .insert_batch(records)
                .await
                .map_err(|error| write_error(error.into()))?;
            if summary.attempted != expected || summary.affected != expected || summary.failed != 0
            {
                return Err(write_error(anyhow::anyhow!(
                    "incomplete staged vector carry for {name}: {:?}",
                    summary.first_error
                )));
            }
        }
        after = page.next_after;
        if after.is_none() {
            return Ok(());
        }
    }
}

/// Move the derived ANN root away before exposing a replacement that starts a
/// new generation. Until rename succeeds, keep it available for rollback.
pub(super) fn publish_without_old_ann(parent: &Path, stage: &Path, target: &Path) -> Result<()> {
    let ann_root = with_extension_suffix(target, ".ann");
    let backup = match fs::symlink_metadata(&ann_root) {
        Ok(metadata) if metadata.file_type().is_dir() => {
            let dir = tempfile::Builder::new()
                .prefix(".khive-sync-ann-")
                .tempdir_in(parent)?;
            fs::rename(&ann_root, dir.path().join("previous"))
                .context("retiring derived ANN state before sync publication")?;
            Some(dir)
        }
        Ok(_) => bail!("sync ANN root {} is not a directory", ann_root.display()),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("reading sync target ANN root"),
    };

    if let Err(error) = fs::rename(stage, target) {
        if let Some(dir) = backup {
            if let Err(restore) = fs::rename(dir.path().join("previous"), &ann_root) {
                let retained = dir.keep();
                bail!(
                    "sync rename failed: {error}; ANN restore failed: {restore}; prior ANN remains in {}",
                    retained.display()
                );
            }
        }
        return Err(error)
            .with_context(|| format!("renaming {} -> {}", stage.display(), target.display()));
    }
    if let Some(dir) = backup {
        dir.close()
            .context("sync published the replacement but could not remove retired ANN state")?;
    }
    Ok(())
}
