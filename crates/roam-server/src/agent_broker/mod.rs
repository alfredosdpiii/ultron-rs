//! PR-42 · Place-derived agent networks, inbox/hold controls, durable inter-agent broker, tools, and HTTP routes.

pub mod http;
pub mod manager;
pub mod store;
pub mod tools;
pub mod types;

pub use http::{
    AGENT_NETWORK_ASK_PATH, AGENT_NETWORK_INBOX_PATH, AGENT_NETWORK_LEAVE_PATH, AGENT_NETWORK_MESSAGE_PATH,
    AGENT_NETWORK_MESSAGES_PATH, AGENT_NETWORK_PEERS_PATH, AGENT_NETWORK_REGISTER_PATH, AGENT_NETWORK_REPLY_PATH,
    AGENT_NETWORK_STATUS_PATH, AGENT_NETWORK_STOP_PATH, register_agent_network_routes,
};
pub use manager::AgentBrokerManager;
pub use store::AgentBrokerStore;
pub use tools::{
    AGENT_ASK_TOOL, AGENT_INBOX_SET_TOOL, AGENT_MESSAGE_TOOL, AGENT_NETWORK_LIST_TOOL, AGENT_REPLY_TOOL,
    AGENT_STOP_TOOL, register_agent_network_tools,
};
pub use types::{
    AgentBrokerError, AgentMessage, AgentMessageKind, AgentMessageStatus, BrokerStatusView, BrokerStoreSnapshot,
    DEFAULT_STOP_DRAIN_MS, InboxSettings, LeaveNetworkRequest, ListPeersResponse, PeerSessionView,
    ReconcileRedeliveryReport, RegisterSessionRequest, ReplyMessageRequest, SendMessageRequest, SessionNetworkRecord,
    StopAgentRequest, StopAgentResponse, UpdateInboxRequest,
};
