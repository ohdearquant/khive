//! Backend-agnostic GQL/SPARQL parsing and SQL compilation.

pub mod ast;
pub mod compilers;
pub mod error;
pub mod language;
pub mod parsers;
pub mod validate;

pub use ast::{GqlQuery, QueryValue, ReturnItem, WhereExpr};
pub use compilers::sql::{
    compile, compile_with_mailbox, compile_with_mailbox_and_match_tuple_probe, CompileOptions,
    CompiledMatchTupleProbe, CompiledQuery, QueryMailboxScope, TruncationCheck,
};
pub use error::QueryError;
pub use language::{parse, parse_auto, QueryLanguage};
pub use validate::{validate, validate_pattern_shape, validate_with_warnings, MAX_DEPTH};
