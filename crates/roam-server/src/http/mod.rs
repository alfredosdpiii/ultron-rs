//! HTTP/1.1 request parser, `base_routes` prefix aliasing, and admission-gated router.

pub mod bench;
pub mod parser;
pub mod router;

pub use bench::{
    AdmissionBenchConfig, AdmissionBenchReport, DEFAULT_ADMISSION_HANDSHAKES, DEFAULT_ADMISSION_P95_CAP_MS,
    run_admission_bench,
};

pub use parser::{
    HTTP_READ_TIMEOUT, HttpParseError, MAX_HTTP_BODY_BYTES, MAX_HTTP_HEADER_BYTES, ParsedHttpRequest, read_http_request,
};
pub use router::{
    AdmittedHttpRequest, BASE_PREFIX, HEALTH_PATH, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse, RouteConflictError,
    RouteHandler, SIGNED_IN_PATH, WEB_BASE_PATH, WEB_METRICS_PATH, WebBaseMeta, base_routes,
};
