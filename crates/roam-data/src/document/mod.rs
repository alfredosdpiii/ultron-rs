//! Versioned Chord document storage (`Base`/`Delta` lineage, optimistic concurrency, retirement, host indexing).

pub mod store;

pub use store::{
    DocumentAddress, DocumentHistory, DocumentRecord, DocumentRevision, DocumentSpec, LoadedDocument, RevisionKind,
    change_document, create_document, find_document, find_document_at_seq, list_document_incarnations,
    list_documents_by_host, list_documents_by_scope, load_document, load_document_at_seq, retire_document,
};
