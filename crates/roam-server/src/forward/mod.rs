//! Scoped port forwards (`PortForward`, `PortCarrier` registry, isolated HTTP/WS proxy,
//! agent tools, and authenticated `/_pi-roam/ports/*` + `/_p4/ports/*` routes).

pub mod carrier;
pub mod headers;
pub mod http;
pub mod manager;
pub mod proxy;
pub mod tools;
pub mod types;

pub use carrier::{
    CarrierBinding, CarrierDescriptor, CarrierFuture, LOCAL_CARRIER_ID, LocalLoopbackCarrier, PortCarrier,
    PortCarrierRegistry, SSH_CARRIER_ID, SshTunnelCarrier,
};
pub use headers::{
    ForwardOriginContext, sanitize_downstream_response_headers, sanitize_redirect_location,
    sanitize_upstream_request_headers, sanitize_upstream_target, strip_roam_cookies, strip_roam_ws_subprotocols,
};
pub use http::{
    PORTS_CARRIERS_PATH, PORTS_GRANT_PATH, PORTS_LIST_PATH, PORTS_OPEN_PATH, PORTS_PROXY_COMPAT_PREFIX,
    PORTS_PROXY_PREFIX, PORTS_REVOKE_PATH, PORTS_VISIBILITY_PATH, PORTS_WITHDRAW_PATH, handle_port_proxy_stream,
    parse_port_proxy_path, register_port_routes,
};
pub use manager::{AdmittedProxyRequest, FORWARD_GRANT_HEADER, PortForwardManager};
pub use proxy::{ActiveConnGuard, ActiveConnectionRegistry, forward_error_response, proxy_forward_connection};
pub use tools::{PORTS_LIST_TOOL, PORTS_OPEN_TOOL, PORTS_TOOL_NAMESPACE, PORTS_WITHDRAW_TOOL, register_port_tools};
pub use types::{
    ForwardError, ForwardState, ForwardVisibility, MAX_FORWARD_NAME_LEN, OpenForwardRequest, PortForward,
    normalize_public_addr, validate_forward_name, validate_target,
};
