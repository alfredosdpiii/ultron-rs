//! MCP server discovery, stdio/HTTP-SSE transport adapters, tool naming,
//! live credential/config revocation, and authenticated HTTP routes.

pub mod config;
pub mod http;
pub mod manager;
pub mod transport;
pub mod types;

pub use config::{
    compute_schema_hash, disambiguate_server_tools, hashed_part, load_mcp_json_file, name_part, parse_mcp_json,
    resolve_server_sources,
};
pub use http::{
    MCP_CALL_PATH, MCP_REFRESH_PATH, MCP_REMOVE_PATH, MCP_REVOKE_PATH, MCP_SERVERS_PATH, MCP_TOOLS_PATH,
    register_mcp_routes,
};
pub use manager::McpManager;
pub use transport::{
    HttpRpcEndpoint, StdioMcpClient, build_filtered_stdio_env, parse_jsonrpc_frame, parse_tools_list_result,
};
pub use types::{
    DEFAULT_CALL_TIMEOUT_MS, DEFAULT_SHUTDOWN_WAIT_MS, MCP_MAX_FRAME_BYTES, McpCredentialRecord, McpError,
    McpNamedTool, McpOrigin, McpRefreshReport, McpResolvedServer, McpServerConfig, McpServerSummary, McpSourceKind,
    McpToolCallRequest, McpToolCallResult, McpToolSpec, McpTransportConfig, SAFE_STDIO_ENV_KEYS,
};
