//! Content-addressed (`sha256`) binary attachment store, streaming uploads, range reads, auth, and orphan GC.

pub mod store;
pub mod stream;

pub use store::{
    AllowAllAuthorizer, AttachmentAction, AttachmentAuthorizer, AttachmentContext, AttachmentError, AttachmentId,
    AttachmentLimits, AttachmentMeta, AttachmentStore, ByteRange, GcReport, ScopeAuthorizer, sha256_hex,
};
pub use stream::{AttachmentDownloadStream, UploadSession};
