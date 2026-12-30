//! Gateway model provider and MCP adapters reusing `crate::providers` and `crate::mcp` port shapes.

use super::types::{GatewayMcpServerDescriptor, GatewayMcpToolDescriptor, GatewayModelDescriptor, RadiusServiceError};
use crate::mcp::types::{McpOrigin, McpSourceKind, McpTransportConfig};
use crate::providers::types::ProviderKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayModelCallRequest {
    pub model_id: String,
    pub prompt: String,
    #[serde(default)]
    pub max_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayModelCallResponse {
    pub model_id: String,
    pub provider_kind: String,
    pub session_id: String,
    pub output_text: String,
    pub tokens_used: u64,
    pub cost_micros: u64,
    pub gateway_rtt_ms: u64,
    pub overhead_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayMcpCallRequest {
    pub server_id: String,
    pub tool_name: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayMcpCallResponse {
    pub server_id: String,
    pub tool_name: String,
    pub session_id: String,
    pub result: Value,
    pub gateway_rtt_ms: u64,
    pub overhead_ms: u64,
}

/// Bridges Radius gateway models onto the existing `providers` port kinds.
#[derive(Clone, Debug)]
pub struct RadiusProviderCatalog {
    models: BTreeMap<String, GatewayModelDescriptor>,
}

impl Default for RadiusProviderCatalog {
    fn default() -> Self {
        let mut models = BTreeMap::new();
        models.insert(
            "radius/gpt-5.4-mini".to_owned(),
            GatewayModelDescriptor {
                id: "radius/gpt-5.4-mini".to_owned(),
                provider_kind: ProviderKind::OpenAiResponses.slug().to_owned(),
                available: true,
                cost_per_call_micros: 1_500,
            },
        );
        models.insert(
            "radius/claude-sonnet".to_owned(),
            GatewayModelDescriptor {
                id: "radius/claude-sonnet".to_owned(),
                provider_kind: ProviderKind::AnthropicMessages.slug().to_owned(),
                available: true,
                cost_per_call_micros: 2_500,
            },
        );
        Self { models }
    }
}

impl RadiusProviderCatalog {
    pub fn list(&self, gateway_available: bool) -> Vec<GatewayModelDescriptor> {
        self.models
            .values()
            .cloned()
            .map(|mut m| {
                if !gateway_available {
                    m.available = false;
                }
                m
            })
            .collect()
    }

    pub fn upsert_model(&mut self, model: GatewayModelDescriptor) {
        self.models.insert(model.id.clone(), model);
    }

    pub fn set_model_available(&mut self, model_id: &str, available: bool) -> bool {
        if let Some(m) = self.models.get_mut(model_id) {
            m.available = available;
            true
        } else {
            false
        }
    }

    pub fn resolve_model(&self, model_id: &str) -> Result<&GatewayModelDescriptor, RadiusServiceError> {
        let model = self
            .models
            .get(model_id)
            .ok_or_else(|| RadiusServiceError::ProviderUnavailable(format!("unknown gateway model `{model_id}`")))?;
        if !model.available {
            return Err(RadiusServiceError::ProviderUnavailable(format!(
                "gateway model provider for `{model_id}` is currently unavailable"
            )));
        }
        Ok(model)
    }
}

/// Bridges Radius gateway MCP servers onto the existing `mcp` port transport & origin shapes.
#[derive(Clone, Debug)]
pub struct RadiusMcpCatalog {
    servers: BTreeMap<String, GatewayMcpServerDescriptor>,
}

impl Default for RadiusMcpCatalog {
    fn default() -> Self {
        let mut servers = BTreeMap::new();
        servers.insert(
            "radius".to_owned(),
            GatewayMcpServerDescriptor {
                server_id: "radius".to_owned(),
                endpoint_url: "/mcp".to_owned(),
                available: true,
                tools: vec![
                    GatewayMcpToolDescriptor {
                        name: "radius_status".to_owned(),
                        description: "Inspect Radius gateway status and quota".to_owned(),
                    },
                    GatewayMcpToolDescriptor {
                        name: "radius_echo".to_owned(),
                        description: "Echo arguments through the Radius MCP gateway".to_owned(),
                    },
                ],
            },
        );
        Self { servers }
    }
}

impl RadiusMcpCatalog {
    pub fn list(&self, gateway_available: bool) -> Vec<GatewayMcpServerDescriptor> {
        self.servers
            .values()
            .cloned()
            .map(|mut s| {
                if !gateway_available {
                    s.available = false;
                }
                s
            })
            .collect()
    }

    pub fn upsert_server(&mut self, server: GatewayMcpServerDescriptor) {
        self.servers.insert(server.server_id.clone(), server);
    }

    pub fn set_server_available(&mut self, server_id: &str, available: bool) -> bool {
        if let Some(s) = self.servers.get_mut(server_id) {
            s.available = available;
            true
        } else {
            false
        }
    }

    pub fn resolve_tool(
        &self,
        server_id: &str,
        tool_name: &str,
    ) -> Result<&GatewayMcpServerDescriptor, RadiusServiceError> {
        let server = self
            .servers
            .get(server_id)
            .ok_or_else(|| RadiusServiceError::McpUnavailable(format!("unknown gateway MCP server `{server_id}`")))?;
        if !server.available {
            return Err(RadiusServiceError::McpUnavailable(format!(
                "gateway MCP server `{server_id}` is currently unavailable"
            )));
        }
        if !server.tools.iter().any(|t| t.name == tool_name) {
            return Err(RadiusServiceError::NotFound(format!(
                "tool `{tool_name}` not found on gateway MCP server `{server_id}`"
            )));
        }
        Ok(server)
    }

    pub fn build_mcp_port_binding(
        &self,
        gateway_origin: &str,
        machine_id: &str,
        server_id: &str,
        bearer_token: &str,
    ) -> Result<(McpOrigin, McpTransportConfig), RadiusServiceError> {
        let server = self
            .servers
            .get(server_id)
            .ok_or_else(|| RadiusServiceError::McpUnavailable(format!("unknown gateway MCP server `{server_id}`")))?;
        let url = format!(
            "{}/{}",
            gateway_origin.trim_end_matches('/'),
            server.endpoint_url.trim_start_matches('/')
        );
        let mut headers = BTreeMap::new();
        headers.insert("Authorization".to_owned(), format!("Bearer {bearer_token}"));
        let origin = McpOrigin {
            source_kind: McpSourceKind::ConfiguredThing,
            source_path: None,
            machine_id: machine_id.to_owned(),
            trusted: true,
            launch_consent: true,
            shadowed_sources: Vec::new(),
        };
        let transport = McpTransportConfig::Http {
            url,
            headers,
            credential_id: Some("radius-gateway-session".to_owned()),
            sse_enabled: true,
        };
        Ok((origin, transport))
    }
}
