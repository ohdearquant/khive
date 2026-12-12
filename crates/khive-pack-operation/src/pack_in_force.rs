//! The version of an operation type in force at a time (ADR-222 A44.6). Each published version
//! keeps the time it takes effect from. A version is in force at a time when it is approved and
//! takes effect by then, or when it names no approvers, takes effect by then and no earlier version
//! of its type names approvers. `open` with no version takes the greatest version in force: the
//! effective time decides only when a version starts, never which of two versions in force is taken.

use super::approving::{
    approvals, approvals_of_type, carried_approvals, counted_approvals, Approval, Carry,
};
use super::{
    col_i64, col_opt_i64, col_opt_text, col_text, format_time, json, stmt, text, BTreeMap,
    NamespaceToken, OperationPack, Params, Refusal, RuntimeError, Value,
};

/// One published version of a type, read against the approvals of one namespace.
pub(super) struct VersionState {
    pub(super) version: i64,
    pub(super) effective_from_us: i64,
    /// The actor that published the version; null for one published before the store kept it.
    pub(super) author: Option<String>,
    /// When the version was published. Its `effective_from` is set by that call and no other, so
    /// this and `author` say who set the date and when (A44.6).
    pub(super) published_at_us: i64,
    /// The proposal an approval published it from (A23.1).
    pub(super) proposal: Option<String>,
    /// Whether the version gives `approvers`. One that gives none is never approved (A21.1).
    pub(super) names_approvers: bool,
    pub(super) approved: bool,
    /// Its parts, each with the roles that may approve it, the approvals that count for it and
    /// those that do not.
    pub(super) parts: Vec<Value>,
    /// The approval rows read for it: its own and those it takes from the versions below it.
    pub(super) read: Vec<Approval>,
}

/// What `open` asks for: a version it names, opened all the same when `unapproved` is given, or
/// the version in force at a time.
pub(super) enum Pick {
    Named { version: i64, unapproved: bool },
    InForceAt(i64),
}

/// The version `open` pins, and whether no approval stands behind it.
pub(super) struct Chosen {
    pub(super) version: i64,
    pub(super) unapproved: bool,
}

/// The place of `version` among the states of its type.
pub(super) fn state_index(
    states: &[VersionState],
    type_id: &str,
    version: i64,
) -> Result<usize, RuntimeError> {
    states
        .iter()
        .position(|state| state.version == version)
        .ok_or_else(|| {
            RuntimeError::Internal(format!(
                "{type_id} v{version} is not among the versions its namespace publishes"
            ))
        })
}

/// A version that names no approvers is in force without approval while no earlier version of
/// its type names approvers.
pub(super) fn without_approval(states: &[VersionState], index: usize) -> bool {
    !states[index].names_approvers && !states[..index].iter().any(|held| held.names_approvers)
}

/// Whether `states[index]` is in force at `at_us`.
pub(super) fn in_force(states: &[VersionState], index: usize, at_us: i64) -> bool {
    let state = &states[index];
    state.effective_from_us <= at_us && (state.approved || without_approval(states, index))
}

/// The greatest version in force at `at_us`. A version's effective time decides only when it
/// starts: it never puts an earlier version ahead of a later one that is in force (A44.6).
pub(super) fn version_in_force(states: &[VersionState], at_us: i64) -> Option<usize> {
    (0..states.len())
        .filter(|index| in_force(states, *index, at_us))
        .max_by_key(|index| states[*index].version)
}

fn time_text(micros: i64) -> String {
    format_time(micros)
        .as_str()
        .map_or_else(|| micros.to_string(), str::to_owned)
}

impl OperationPack {
    /// Every published version of `type_id` in `publishing`, oldest first, each read against the
    /// approvals `approvals_namespace` holds. A version an approval published (A23.1), and a
    /// version 1, counts an approval by the roles its own bytes give. A later version `define`
    /// published counts one only when its own approvers allow the role and, for a part the newest
    /// approved earlier version has, that version allows it too, so publishing a version is no way
    /// around approval. An approval held for an earlier version counts only as `Carry` passes it
    /// on: through the version this one follows and the newest approved version below it.
    pub(super) async fn version_states(
        &self,
        params: &Params,
        token: &NamespaceToken,
        type_id: &str,
        publishing: &str,
        approvals_namespace: &str,
    ) -> Result<Vec<VersionState>, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/definition-states.sql"),
                vec![text(publishing), text(type_id)],
            ))
            .await?;
        drop(reader);
        let mut versions = Vec::with_capacity(rows.len());
        for row in &rows {
            let version = col_i64(row, "version")?;
            let published = self
                .published_type(params, type_id, version, Some(publishing), token)
                .await?;
            if published.digest != col_text(row, "digest")? {
                return Err(RuntimeError::Internal(format!(
                    "{type_id} v{version} of {publishing} read with two digests"
                )));
            }
            versions.push((row, version, published));
        }
        // Approvals are read only when a version names approvers: no other version can be
        // approved, and a store from before approvals were kept holds no table of them.
        let approval_rows = if versions
            .iter()
            .any(|(_, _, published)| published.definition.approvers.is_some())
        {
            let mut reader = self.runtime.sql().reader().await?;
            let held = reader
                .query_all(approvals_of_type(approvals_namespace, type_id))
                .await?;
            drop(reader);
            approvals(&held)?
        } else {
            Vec::new()
        };
        let mut states: Vec<VersionState> = Vec::with_capacity(rows.len());
        // The roles the newest approved version allows for each of its parts.
        let mut approved_roles: Option<BTreeMap<String, Value>> = None;
        for (row, version, published) in versions {
            let mut parts = crate::definition::contract_parts::project(
                &published.definition,
                &published.step_types,
            )
            .map_err(|refusal| params.refused(refusal))?;
            let proposal = col_opt_text(row, "proposal_id")?;
            if let (None, Some(roles)) = (&proposal, &approved_roles) {
                for part in &mut parts {
                    let Some(earlier) = part["part"].as_str().and_then(|name| roles.get(name))
                    else {
                        continue;
                    };
                    let earlier = earlier.as_array().cloned().unwrap_or_default();
                    let allowed: Vec<Value> = part["approvers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|role| earlier.contains(role))
                        .cloned()
                        .collect();
                    part["approvers"] = Value::Array(allowed);
                }
            }
            let author = col_opt_text(row, "published_by")?;
            // `states` holds every version below this one, the two an approval may carry
            // from among them.
            let carry = Carry::to(&states, version);
            let carried = carried_approvals(&approval_rows, version, &carry);
            let (parts, counted) = counted_approvals(parts, &carried, author.as_deref(), false);
            let names_approvers = published.definition.approvers.is_some();
            let approved = counted && names_approvers;
            if approved {
                approved_roles = Some(
                    parts
                        .iter()
                        .filter_map(|part| {
                            Some((part["part"].as_str()?.to_owned(), part["approvers"].clone()))
                        })
                        .collect(),
                );
            }
            // A version published before the store kept the time takes effect from its
            // publication.
            let published_at_us = col_i64(row, "created_at_us")?;
            let effective_from_us =
                col_opt_i64(row, "effective_from_us")?.unwrap_or(published_at_us);
            states.push(VersionState {
                version,
                effective_from_us,
                author,
                published_at_us,
                proposal,
                names_approvers,
                approved,
                parts,
                read: carried,
            });
        }
        Ok(states)
    }

    /// The version `open` pins in `publishing`, read against the approvals of the namespace the
    /// call writes, and whether no approval stands behind it.
    pub(super) async fn choose_version(
        &self,
        params: &Params,
        token: &NamespaceToken,
        type_id: &str,
        publishing: &str,
        pick: Pick,
    ) -> Result<Chosen, RuntimeError> {
        let namespace = token.namespace().as_str().to_owned();
        let states = self
            .version_states(params, token, type_id, publishing, &namespace)
            .await?;
        let as_of_us = match pick {
            Pick::InForceAt(at) => at,
            Pick::Named {
                version,
                unapproved,
            } => {
                let index = state_index(&states, type_id, version)?;
                if states[index].approved {
                    return Ok(Chosen {
                        version,
                        unapproved: false,
                    });
                }
                if unapproved || without_approval(&states, index) {
                    return Ok(Chosen {
                        version,
                        unapproved: true,
                    });
                }
                return Err(params.refused(Refusal::new(
                "version_unapproved",
                format!(
                    "{type_id} v{version} of {publishing} is not approved in {namespace}: each of its parts needs an approval that counts there (operation.contract); give unapproved: true to open it all the same"
                ),
            )));
            }
        };
        if let Some(index) = version_in_force(&states, as_of_us) {
            let state = &states[index];
            return Ok(Chosen {
                version: state.version,
                unapproved: !state.approved,
            });
        }
        let Some(newest) = states.last() else {
            return Err(RuntimeError::Internal(format!(
                "{publishing} publishes no version of {type_id}"
            )));
        };
        Err(params.refused(Refusal::new(
            "no_version_in_force",
            format!(
                "no version of {type_id} of {publishing} is in force at {}; the newest published version is v{}, {} in {namespace}, effective from {}",
                time_text(as_of_us),
                newest.version,
                if newest.approved { "approved" } else { "not approved" },
                time_text(newest.effective_from_us),
            ),
        )))
    }
}

/// The members `contract` gives for the version at `index`: when it takes effect, who set that
/// time and when (the call that published the version), and whether it is in force at `as_of_us`.
pub(super) fn in_force_view(
    view: &mut Value,
    states: &[VersionState],
    index: usize,
    as_of_us: i64,
) {
    let state = &states[index];
    view["effective_from"] = format_time(state.effective_from_us);
    view["effective_from_set"] = json!({
        "by": state.author,
        "at": format_time(state.published_at_us),
    });
    view["in_force"] = json!(in_force(states, index, as_of_us));
    view["as_of"] = format_time(as_of_us);
}
