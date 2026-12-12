//! khive-types — core primitives and substrate data types.
//!
//! `#![no_std]` compatible. Minimal dependencies. No ID generation, no clock
//! access, no panics. Substrate structs (Note, Entity, Event) are merged into
//! this crate — they are the data shape that the rest of the runtime operates on.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

pub mod agent;
pub mod app;
#[cfg(feature = "serde")]
pub mod canonical_json;
pub mod edge;
pub mod edge_rules;
pub mod email_address;
pub mod entity;
pub mod entity_alias;
pub mod entity_type;
#[cfg(feature = "std")]
pub mod env;
pub mod error;
pub mod event;
pub mod hash;
pub mod header;
pub mod id;
#[cfg(feature = "serde")]
pub mod json_type;
pub mod khive_error;
pub mod namespace;
pub mod note;
pub mod operation;
pub mod pack;
pub mod refusal;
pub mod sql_like;
pub mod substrate;
#[cfg(feature = "serde")]
pub mod tag_match;
pub mod timestamp;
pub mod vector;

pub use agent::{AgentRecord, AgentState, TerminalReason};
pub use app::{
    AppManifest, AppVerb, InstallRefusal, LifecycleClass, OwnedNames, Residency, RightsClass,
    RowSubstrate, RowTypeDecl,
};
#[cfg(feature = "serde")]
pub use canonical_json::canonical_json_bytes;
pub use edge::{EdgeCategory, EdgeRelation};
pub use edge_rules::{
    base_entity_endpoint_rules, base_entity_rule_allows, endpoint_matches,
    BASE_ENTITY_ENDPOINT_RULES,
};
pub use entity::{validate_edge_weight, Entity, EntityKind, ImportKindPolicy, Link, PropertyValue};
pub use entity_alias::{EntityAlias, EntityAliasOrigin};
pub use entity_type::{
    to_snake_case, EntityTypeDef, EntityTypeError, EntityTypeRegistry, ResolvedEntityType,
};
pub use error::{TypeError, UnknownVariant};
pub use event::{
    AggregateRef, ApplyResult, Event, EventBuilder, EventKind, EventOutcome, EventPayload,
    EventSink, ProposalAppliedPayload, ProposalDecision, ProposalReviewedPayload,
    ProposalWithdrawnPayload, RerankExecutedPayload, RerankerKind, ToolCalledPayload,
    ToolCheckDecidedPayload, ToolRegistrationChangedPayload, ToolRegistrationRestoredPayload,
    ToolSourceCorrectedPayload,
};
#[cfg(feature = "serde")]
pub use event::{
    EntityDraft, NoteDraft, ProposalChangeset, ProposalCreatedPayload, ProposalEdgeDraft,
    ProposalEdgeKey, ProposalEntityPatch,
};
pub use hash::{fnv1a_64, Hash32};
pub use header::Header;
pub use id::{is_lowercase_hex, Id128, ParseIdError};
#[cfg(feature = "serde")]
pub use json_type::json_type_name;
pub use khive_error::{Details, ErrorCode, ErrorDomain, ErrorKind, KhiveError, RetryHint};
pub use namespace::Namespace;
pub use note::{Note, NoteStatus};
// REASON: `VerbDef` is marked `#[deprecated]` in pack.rs but still re-exported
// here for callers that have not yet migrated to `HandlerDef`.
// Remove this allow once all downstream crates are migrated.
#[allow(deprecated)]
pub use pack::VerbDef;
pub use pack::{
    EdgeEndpointRule, EndpointKind, HandlerDef, IdResolutionMode, NoteEmbeddingPolicy,
    NoteEmbeddingPolicySpec, NoteKindSpec, NoteLifecycleSpec, NotePropertyPolicySpec, Pack,
    PackColumnAddition, PackColumnAffinity, PackPostgresMigration, PackSchemaPlan,
    PackTableReplacement, ParamDef, PropertyPolicy, VerbCategory, VerbPresentationPolicy,
    Visibility, RESERVED_ENVELOPE_ARGS,
};
pub use refusal::RefusalReason;
pub use sql_like::escape_like_literal;
pub use substrate::{SubstrateKind, SUBSTRATE_COUNT};
#[cfg(feature = "serde")]
pub use tag_match::tag_contains;
pub use timestamp::Timestamp;
pub use vector::DistanceMetric;

pub use operation::{OperationAttribution, RefResolution};
