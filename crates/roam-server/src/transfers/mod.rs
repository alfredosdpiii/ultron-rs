//! Machine file transfers: atomic streamed uploads, live directory watch broadcast, and HTTP routes.

pub mod http;
pub mod upload;
pub mod watch;

pub use http::{
    FILES_DOWNLOAD_PATH, FILES_EVENTS_PATH, FILES_GRANT_ISSUE_PATH, FILES_GRANT_REVOKE_PATH, FILES_LIST_PATH,
    FILES_MENTIONS_PATH, FILES_PREVIEW_PATH, FILES_RAW_PATH, FILES_UPLOAD_CANCEL_PATH, FILES_UPLOAD_CHUNK_PATH,
    FILES_UPLOAD_FINISH_PATH, FILES_UPLOAD_START_PATH, HEADER_MACHINE_ID, HEADER_SIGN_IN, HEADER_WORK_LEASE,
    TransferService, register_transfer_routes,
};
pub use upload::{
    ConflictPolicy, MAX_UPLOAD_BYTES, UploadFinalizeResult, UploadManager, UploadProgress, UploadStartRequest,
    format_sha256_hex, resolve_destination_path, validate_upload_filename,
};
pub use watch::{DirectoryWatchEvent, DirectoryWatchHub, DirectoryWatchNotice};
