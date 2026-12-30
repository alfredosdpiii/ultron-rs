//! Radius service adapters bridging `machine`, `providers`, `mcp`, `terminal_attach`, and `forward` ports.

pub mod forward_terminal;
pub mod gateway;
pub mod machine;
pub mod manager;
pub mod provider_mcp;
pub mod types;

pub use forward_terminal::{
    RadiusForwardCarrier, RadiusForwardPool, RadiusForwardRecord, RadiusTerminalPool, RadiusTerminalSession,
};
pub use gateway::{GatewayHttpResponse, gateway_http_json, parse_http_origin};
pub use machine::{RadiusMachine, RadiusMachineConnector, RadiusMachinePool, RemoteFileOp, RemoteFileOpResult};
pub use manager::RadiusServicesManager;
pub use provider_mcp::{
    GatewayMcpCallRequest, GatewayMcpCallResponse, GatewayModelCallRequest, GatewayModelCallResponse, RadiusMcpCatalog,
    RadiusProviderCatalog,
};
pub use types::{
    ActiveStreamHandle, BillingVisibility, DEFAULT_COST_CAP_MICROS, DEFAULT_LEASE_TTL_MS, DEFAULT_MAX_ACTIVE_LEASES,
    DEFAULT_REQUEST_QUOTA_LIMIT, DEFAULT_TOKEN_QUOTA_LIMIT, ExecutionTarget, GatewayMcpServerDescriptor,
    GatewayMcpToolDescriptor, GatewayModelDescriptor, GatewayServiceCatalog, MachineLease, QuotaSnapshot,
    RADIUS_CARRIER_ID, RADIUS_MACHINE_KIND, RadiusAuthGate, RadiusMachineLifecycleState, RadiusMachineRecord,
    RadiusServiceError, RemoteAccessPolicy, ServiceSpan, SessionExecutionContext, TeardownReport,
};
