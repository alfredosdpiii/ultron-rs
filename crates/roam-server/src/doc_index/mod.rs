pub mod http;
pub mod index;
pub mod markdown;
pub mod tools;
pub mod types;

pub use http::{
    DOCS_LIST_PATH, DOCS_OUTLINE_PATH, DOCS_READ_PATH, DOCS_SECTION_PATH, PROMPT_ASSEMBLE_PATH, PROMPT_SOURCES_PATH,
    PROMPT_TEMPLATE_EXPAND_PATH, PromptDocsService, register_prompt_docs_routes,
};
pub use index::{BUILTIN_DOC_IDS, DocIndex, validate_doc_id};
pub use markdown::{doc_title_and_summary, extract_outline, extract_section, heading_slug};
pub use tools::{
    DOCS_LIST_TOOL, DOCS_OUTLINE_TOOL, DOCS_READ_TOOL, DOCS_SECTION_TOOL, PROMPT_PREVIEW_TOOL, register_doc_tools,
};
pub use types::{
    DEFAULT_MAX_DOC_BYTES, DocError, DocOutline, DocReadResult, DocScope, DocSectionResult, DocSummary, OutlineHeading,
    PluginDocSource,
};
