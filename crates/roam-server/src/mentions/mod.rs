//! Server mention source registry, opaque mention tokens, worker-side resolve-at-send
//! expansion, and authenticated HTTP routes (`/_ultron-roam/mentions/*`).

pub mod expand;
pub mod http;
pub mod registry;
pub mod token;

pub use expand::{
    DEFAULT_MAX_MENTIONS, DEFAULT_MAX_PER_MENTION_BYTES, DEFAULT_MAX_TOTAL_BYTES, DEFAULT_MAX_TOTAL_TOKENS,
    ExpandLimits, ExpandOutcome, MentionResolution, ResolvedTraceEntry, SendMentionContext, resolve_mentions_at_send,
};
pub use http::{
    MENTIONS_LOOKUP_PATH, MENTIONS_REGISTER_SOURCE_PATH, MENTIONS_RESOLVE_PATH, MENTIONS_REVOKE_TARGET_PATH,
    MENTIONS_SOURCES_PATH, MentionService, register_mention_routes,
};
pub use registry::{
    DEFAULT_LOOKUP_LIMIT, MAX_LOOKUP_LIMIT, MentionCandidate, MentionLookupPage, MentionLookupQuery, MentionRecord,
    MentionRegistry, MentionSourceDescriptor, RegisterCandidateInput, TargetStatus,
};
pub use token::{
    MentionKind, MentionRef, MentionTokenError, TOKEN_PREFIX, TOKEN_SUFFIX, escape_xml_attr, escape_xml_text,
    extract_mention_tokens, is_valid_plugin_kind, sanitize_display_label, sanitize_target_id, truncate_utf8_bytes,
};
