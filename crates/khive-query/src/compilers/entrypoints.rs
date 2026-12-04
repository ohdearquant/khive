use super::{
    compile_fixed_length, compile_mixed_length, compile_variable_length, CompileOptions,
    CompiledQuery, QueryMailboxScope,
};
use crate::language::read_only_error;
use crate::validate::validate_with_warnings;
use crate::{GqlQuery, QueryError, QueryValue};

/// Compiles `query` to parameterized, read-only SQL under `opts`.
///
/// The returned parameter vector is ordered to match the statement's `?N` placeholders.
///
/// # Errors
///
/// Returns [`QueryError`] when validation fails, a construct is unsupported,
/// a projection cannot be lowered, or a bound limit/value is invalid.
/// See `crates/khive-query/docs/api/sql-compilation.md` for compilation paths.
pub fn compile(query: &GqlQuery, opts: &CompileOptions) -> Result<CompiledQuery, QueryError> {
    compile_scoped(query, opts, None, None).map(|(query, _)| query)
}

/// Compiles under a caller-derived message partition before matching and paging.
///
/// This is a pure lowering API, not an authorization or actor-resolution boundary.
/// Namespace filtering and all other [`compile`] behavior remain unchanged.
///
/// # Errors
///
/// Returns the same validation and lowering errors as [`compile`].
pub fn compile_with_mailbox(
    query: &GqlQuery,
    opts: &CompileOptions,
    mailbox: &QueryMailboxScope,
) -> Result<CompiledQuery, QueryError> {
    compile_scoped(query, opts, Some(mailbox), None).map(|(query, _)| query)
}

/// Bounded count of the visible, filtered tuples of a connected MATCH.
#[derive(Debug)]
pub struct CompiledMatchTupleProbe {
    pub sql: String,
    pub params: Vec<QueryValue>,
}

/// Compile a page and, for connected comma-separated MATCH, its bounded count.
/// The runtime must execute both statements in the same read snapshot.
///
/// `witness_limit` is the positive cap-plus-one bound on rows the count can
/// observe. Single-path queries return no probe.
pub fn compile_with_mailbox_and_match_tuple_probe(
    query: &GqlQuery,
    opts: &CompileOptions,
    mailbox: &QueryMailboxScope,
    witness_limit: i64,
) -> Result<(CompiledQuery, Option<CompiledMatchTupleProbe>), QueryError> {
    if witness_limit <= 0 {
        return Err(QueryError::InvalidInput(
            "connected MATCH tuple witness limit must be positive".into(),
        ));
    }
    compile_scoped(query, opts, Some(mailbox), Some(witness_limit))
}

fn compile_scoped(
    query: &GqlQuery,
    opts: &CompileOptions,
    mailbox: Option<&QueryMailboxScope>,
    witness_limit: Option<i64>,
) -> Result<(CompiledQuery, Option<CompiledMatchTupleProbe>), QueryError> {
    if query.pattern.elements.is_empty() {
        return Err(QueryError::Compile("empty pattern".into()));
    }

    let mut query = query.clone();
    let warnings = validate_with_warnings(&mut query)?;

    let (mut compiled, probe) = if query.pattern.has_variable_length() {
        let compiled = if query.pattern.edges().count() > 1 {
            compile_mixed_length(&query, opts, mailbox)?
        } else {
            compile_variable_length(&query, opts, mailbox)?
        };
        (compiled, None)
    } else {
        compile_fixed_length(&query, opts, mailbox, witness_limit)?
    };
    compiled.warnings.extend(warnings);

    // Fail closed if a future lowering path accidentally emits a mutation.
    assert_select_only(&compiled.sql)?;
    if let Some(ref probe) = probe {
        assert_select_only(&probe.sql)?;
    }

    Ok((compiled, probe))
}

/// Enforces the compiler's SELECT/WITH-only invariant; the reader is the security boundary.
pub(super) fn assert_select_only(sql: &str) -> Result<(), QueryError> {
    let first = sql.split_whitespace().next().unwrap_or("").to_uppercase();
    if first == "SELECT" || first == "WITH" {
        return Ok(());
    }
    Err(read_only_error(QueryError::Compile))
}
