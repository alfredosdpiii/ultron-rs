//! The `mcp` gateway (`extensions/mcp/index.ts`): the one extension tool through which the REPL's
//! `mcp` namespace (runtime.py `tools_api.Mcp`) reaches the servers of `mcp.json`. MCP tools are
//! never model tools: the model calls `rlm`, a cell calls `await mcp.call(...)`, the kernel sends
//! a `tools.call` host request for `mcp`, and the host runs [`Gateway::execute`] on the call's
//! thread.
//!
//! Servers come from `<agentDir>/mcp.json` and, in trusted projects, `<cwd>/.pi/mcp.json`. Each
//! connects on first use (`lifecycle: "eager"` or `"keep-alive"`: in the background when the
//! session starts), is reused by every later call, reconnects after it drops, and closes with the
//! session. Values a server's env or headers resolve to are handed to the session's output masker.
//!
//! A gateway error is a result, not a failure: its text says what to do next and `details.error`
//! names it, which the REPL raises as `McpError`. Only a cancelled call fails.

use crate::CancelToken;
use crate::config::{LoadedConfig, ServerEntry, load_config, tool_exposure};
use crate::connection::{Connection, ConnectionEnv, ServerState};
use crate::json_object;
use crate::results::{
    convert_mcp_result, is_mcp_app_resource, listed, save_to_temp_file, text_of, to_model_content,
};
use jsrt::sync;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use ultron_json::{JsonMap, JsonValue};

/// The gateway tool's name: the REPL's `mcp` namespace calls it.
pub const MCP_GATEWAY_TOOL: &str = "mcp";
pub const MCP_GATEWAY_LABEL: &str = "MCP";

/// The gateway tool's JSON schema (`GATEWAY_PARAMETERS`).
pub fn gateway_parameters() -> JsonValue {
    let str_prop = |description: &str| {
        json_object([
            ("type", JsonValue::from("string")),
            ("description", JsonValue::from(description)),
        ])
    };
    let args_prop = json_object([
        (
            "anyOf",
            JsonValue::Array(vec![
                json_object([("type", JsonValue::from("string"))]),
                json_object([
                    ("type", JsonValue::from("object")),
                    ("additionalProperties", JsonValue::Bool(true)),
                ]),
            ]),
        ),
        (
            "description",
            JsonValue::from(
                "Tool arguments as a JSON object, or as a JSON string encoding one",
            ),
        ),
    ]);
    let properties = json_object([
        ("tool", str_prop("MCP tool to call")),
        ("args", args_prop),
        ("connect", str_prop("Server to connect (or reconnect)")),
        ("describe", str_prop("Tool to describe")),
        (
            "instructions",
            str_prop("Server whose usage instructions to return"),
        ),
        ("search", str_prop("Words to find tools by")),
        ("limit", json_object([("type", JsonValue::from("number"))])),
        (
            "server",
            str_prop("Server name: lists its tools, or narrows the other modes"),
        ),
        (
            "resources",
            json_object([(
                "description",
                JsonValue::from("true (or a server name) lists resources"),
            )]),
        ),
        ("read", str_prop("URI of a resource to read; needs server")),
    ]);
    json_object([
        ("type", JsonValue::from("object")),
        ("properties", properties),
    ])
}

/// `gatewayDescription`: the worker reads the server names from its `Servers:` line for the
/// runtime guide.
pub fn gateway_description(names: &[String]) -> String {
    let mut parts = vec![
        "MCP gateway: server status, tool listing, description and search, resources, and MCP tool calls."
            .to_string(),
    ];
    if !names.is_empty() {
        parts.push(format!("Servers: {}", names.join(", ")));
    }
    parts.push(
        concat!(
            "From Python use the mcp namespace: await mcp.servers(), mcp.tools(\"server\"), ",
            "mcp.describe(\"tool\"), mcp.search(\"query\"), mcp.call(\"tool\", key=value).",
        )
        .into(),
    );
    parts.join("\n\n")
}

/// `mcpServerNames` of session-worker.ts: the names on the description's `Servers:` line.
pub fn server_names_of(description: &str) -> Vec<String> {
    description
        .lines()
        .find_map(|line| line.strip_prefix("Servers: "))
        .map_or_else(Default::default, |names| {
            names
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(String::from)
                .collect()
        })
}

/// What the REPL learns about the gateway tool.
#[derive(Clone, Debug, PartialEq)]
pub struct GatewayTool {
    pub name: String,
    pub label: String,
    pub description: String,
    pub parameters: JsonValue,
}

#[derive(Clone, Default)]
pub struct GatewayOptions {
    pub agent_dir: PathBuf,
    /// Whether the project's `.pi/mcp.json` may be read.
    pub project_trusted: bool,
    /// Servers to use instead of the `mcp.json` files.
    pub servers: Option<Vec<ServerEntry>>,
    pub env: ConnectionEnv,
    /// Opens the sign-in URL (default: the platform browser).
    pub open_url: Option<config::browser::UrlOpener>,
}

const COMMAND_ACTIONS: [&str; 7] = [
    "connect",
    "disconnect",
    "login",
    "logout",
    "enable",
    "disable",
    "tools",
];
const COMMAND_USAGE: &str = concat!(
    "Usage: /mcp [status | reload | connect | disconnect | ",
    "login | logout | enable | disable | tools <server>]",
);

/// What `/mcp` needs from the client it runs in (`ctx.ui` and `ctx.hasUI` of the extension API).
pub trait CommandUi: Sync {
    /// Whether dialogs can be shown (the menu needs them).
    fn has_ui(&self) -> bool;
    fn notify(&self, message: &str, level: &str);
    /// A choice among `options`; `None` when dismissed.
    fn select(&self, title: &str, options: &[String]) -> Option<String>;
    /// A line of text; `None` when dismissed or when `cancel` ends the dialog.
    fn input(&self, title: &str, placeholder: &str, cancel: &CancelToken) -> Option<String>;
}

/// Notices of a client without dialogs.
#[derive(Default)]
struct Recorded {
    notices: Mutex<Vec<Notice>>,
}

impl CommandUi for Recorded {
    fn has_ui(&self) -> bool {
        false
    }

    fn notify(&self, message: &str, level: &str) {
        sync::lock(&self.notices).push((message.into(), level.into()));
    }

    fn select(&self, _: &str, _: &[String]) -> Option<String> {
        None
    }

    fn input(&self, _: &str, _: &str, _: &CancelToken) -> Option<String> {
        None
    }
}

/// The sign-in prompt over the command's UI (`signInPrompt` of index.ts).
struct Prompt<'a> {
    name: &'a str,
    ui: &'a dyn CommandUi,
    open_url: Option<config::browser::UrlOpener>,
    hint: String,
}

impl crate::oauth::signin::SignInPrompt for Prompt<'_> {
    fn show_authorization_url(&self, url: &str) {
        if let Some(open) = &self.open_url {
            open(url);
        }
        self.ui.notify(
            &format!(
                "Sign in to MCP server \"{}\" in your browser:\n{url}",
                self.name
            ),
            "info",
        );
    }

    /// As in /login: a stray Enter on the empty prompt does not end the sign-in; Esc does.
    fn prompt_for_redirect_url(&self, cancel: &CancelToken) -> Option<String> {
        while !cancel.is_cancelled() {
            let answer = self.ui.input(
                &format!(
                    "MCP sign-in for {}: paste the redirect URL, or wait for the browser. {}",
                    self.name, self.hint
                ),
                "http://127.0.0.1/callback?code=...",
                cancel,
            )?;
            if !answer.trim().is_empty() {
                return Some(answer);
            }
        }
        None
    }
}

/// The `/mcp login` prompt's hint (`unreachableCallbackHint(browserReach())`), from the session's
/// injected environment: whether the browser may not reach the loopback callback (SSH, a
/// container).
pub fn sign_in_hint(env: &ConnectionEnv) -> String {
    let var = |key: &str| env.var.as_ref().and_then(|lookup| lookup(key));
    config::browser::unreachable_callback_hint(config::browser::browser_reach(&var, &|path| {
        Path::new(path).exists()
    }))
}

/// A notice for the user (`ctx.ui.notify`): `(message, level)`.
pub type Notice = (String, String);
pub type NoticeSink = Arc<dyn Fn(&str, &str) + Send + Sync>;

struct Server {
    entry: ServerEntry,
    connection: Option<Arc<Connection>>,
}

#[derive(Default)]
struct State {
    servers: Vec<Server>,
    config_errors: Vec<String>,
    closed: bool,
    tool: Option<GatewayTool>,
    eager: Vec<JoinHandle<()>>,
}

pub struct Gateway {
    options: GatewayOptions,
    state: Mutex<State>,
}

/// An error the gateway reports in `details.error`; `code: None` is any other failure (`error`).
struct GatewayError {
    code: Option<&'static str>,
    message: String,
    details: JsonMap,
}

impl GatewayError {
    fn new(code: &'static str, message: String) -> Self {
        Self {
            code: Some(code),
            message,
            details: JsonMap::new(),
        }
    }

    fn with(mut self, key: &str, value: impl Into<JsonValue>) -> Self {
        self.details.insert(key.into(), value.into());
        self
    }

    fn other(message: String) -> Self {
        Self {
            code: None,
            message,
            details: JsonMap::new(),
        }
    }
}

type Outcome = Result<JsonValue, GatewayError>;

fn text_result(value: impl Into<String>, details: JsonValue) -> JsonValue {
    let block = json_object([
        ("type", JsonValue::from("text")),
        ("text", JsonValue::from(value.into())),
    ]);
    json_object([
        ("content", JsonValue::Array(vec![block])),
        ("details", details),
    ])
}

/// The name the REPL lists a tool under: `<server>_<tool>`, unique across servers.
fn display_name(server: &str, tool: &str) -> String {
    format!("{server}_{tool}")
}

fn tool_name(tool: &JsonValue) -> &str {
    tool.get("name")
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
}

/// A string parameter that is present and non-empty (JavaScript truthiness).
fn param<'a>(params: &'a JsonMap, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .and_then(JsonValue::as_str)
        .filter(|value| !value.is_empty())
}

fn first_line(text: &str) -> &str {
    text.split('\n').next().unwrap_or_default()
}

/// `JSON.stringify(value, null, 2)`.
fn pretty(value: Option<&JsonValue>) -> String {
    value.map_or_else(|| "undefined".into(), jsrt::json::stringify_pretty)
}

/// Score of `tool` for the query words: name matches count more than description matches.
fn search_score(words: &[String], server: &ServerEntry, tool: &JsonValue) -> u32 {
    let name = format!("{} {}", server.name, tool_name(tool)).to_lowercase();
    let description = format!(
        "{} {} {}",
        tool.get("title")
            .and_then(JsonValue::as_str)
            .unwrap_or_default(),
        tool.get("description")
            .and_then(JsonValue::as_str)
            .unwrap_or_default(),
        server
            .config
            .get("description")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
    )
    .to_lowercase();

    let mut score = 0;
    for word in words {
        if name.contains(word.as_str()) {
            score += 2;
        } else if description.contains(word.as_str()) {
            score += 1;
        } else {
            return 0;
        }
    }
    score
}

fn status_of(entry: &ServerEntry, connection: Option<&Arc<Connection>>) -> String {
    if !entry.enabled() {
        return "disabled".into();
    }
    match connection.map(|conn| conn.state()) {
        None => "not connected".into(),
        Some(ServerState::NeedsAuth) => "needs sign-in".into(),
        Some(state) => state.as_str().into(),
    }
}

/// Tools the REPL can reach: `"exposure": "hidden"` (per server or per tool) removes them.
fn visible_tools(entry: &ServerEntry, connection: Option<&Arc<Connection>>) -> Vec<JsonValue> {
    connection
        .map_or_else(Default::default, |conn| conn.tools())
        .into_iter()
        .filter(|tool| tool_exposure(&entry.config, tool_name(tool)) != "hidden")
        .collect()
}

impl Gateway {
    /// The gateway for one session. Servers are known before the session starts: a call may
    /// arrive first.
    pub fn new(mut options: GatewayOptions) -> Arc<Self> {
        if options.env.credentials.is_none() {
            options.env.credentials = Some(Arc::new(crate::oauth::store::CredentialStore::new(
                &options.agent_dir,
                options.env.secrets.clone(),
            )));
        }
        let gateway = Arc::new(Self {
            options,
            state: Mutex::new(State::default()),
        });
        let loaded = gateway.load();
        {
            let mut state = sync::lock(&gateway.state);
            state.servers = loaded
                .servers
                .into_iter()
                .map(|entry| Server {
                    entry,
                    connection: None,
                })
                .collect();
        }
        gateway.ensure_tool();
        gateway
    }

    fn load(&self) -> LoadedConfig {
        match &self.options.servers {
            Some(servers) => LoadedConfig {
                servers: servers.clone(),
                ..LoadedConfig::default()
            },
            None => load_config(
                &self.options.agent_dir,
                &self.options.env.cwd,
                self.options.project_trusted,
            ),
        }
    }

    /// The gateway is registered once there is a server to reach; a profile without MCP servers
    /// has no `mcp` tool.
    fn ensure_tool(&self) {
        let mut state = sync::lock(&self.state);
        if state.tool.is_some() || state.servers.is_empty() {
            return;
        }
        let names: Vec<String> = self
            .load()
            .servers
            .into_iter()
            .filter(ServerEntry::enabled)
            .map(|entry| entry.name)
            .collect();
        state.tool = Some(GatewayTool {
            name: MCP_GATEWAY_TOOL.into(),
            label: MCP_GATEWAY_LABEL.into(),
            description: gateway_description(&names),
            parameters: gateway_parameters(),
        });
    }

    /// The `mcp` tool, once registered.
    pub fn tool(&self) -> Option<GatewayTool> {
        sync::lock(&self.state).tool.clone()
    }

    /// Read the configuration again. Connections of servers whose entry did not change are kept.
    pub fn reload(&self) {
        let loaded = self.load();
        let dropped: Vec<Arc<Connection>> = {
            let mut state = sync::lock(&self.state);
            state.config_errors = loaded.errors;
            let mut previous = std::mem::take(&mut state.servers);
            for entry in loaded.servers {
                let connection = take_unchanged_connection(&mut previous, &entry);
                state.servers.push(Server { entry, connection });
            }
            previous
                .into_iter()
                .filter_map(|server| server.connection)
                .collect()
        };
        for connection in dropped {
            connection.close();
        }
        self.ensure_tool();
    }

    /// `session_start`: reload, then connect `eager` and `keep-alive` servers in the background.
    /// Returns the notices to show (configuration errors); `notify` later receives sign-in prompts
    /// of eager servers.
    pub fn start(self: &Arc<Self>, notify: Option<NoticeSink>) -> Vec<Notice> {
        sync::lock(&self.state).closed = false;
        self.reload();
        let (errors, eager): (Vec<String>, Vec<String>) = {
            let state = sync::lock(&self.state);
            let eager = state
                .servers
                .iter()
                .filter(|server| {
                    server.entry.enabled()
                        && matches!(
                            server.entry.config.get("lifecycle").and_then(JsonValue::as_str),
                            Some("eager" | "keep-alive")
                        )
                })
                .map(|server| server.entry.name.clone())
                .collect();
            (state.config_errors.clone(), eager)
        };

        let mut notices = Vec::new();
        if !errors.is_empty() {
            notices.push((
                format!("MCP configuration:\n{}", errors.join("\n")),
                "warning".into(),
            ));
        }

        for name in eager {
            let gateway = self.clone();
            let notify = notify.clone();
            let handle = std::thread::spawn(move || {
                gateway.connect_eager(&name, notify.as_ref());
            });
            sync::lock(&self.state).eager.push(handle);
        }
        notices
    }

    /// Wait for the background connects [`Gateway::start`] began.
    pub fn settle(&self) {
        let handles = std::mem::take(&mut sync::lock(&self.state).eager);
        for handle in handles {
            drop(handle.join());
        }
    }

    /// `session_shutdown`: close every connection (stdio servers get their stdin closed, then
    /// signals).
    pub fn close(&self) {
        let connections: Vec<Arc<Connection>> = {
            let mut state = sync::lock(&self.state);
            state.closed = true;
            state
                .servers
                .iter()
                .filter_map(|server| server.connection.clone())
                .collect()
        };
        for connection in connections {
            connection.close();
        }
    }

    /// Run the gateway with the tool's params. `Err` only when `cancel` stopped the call.
    pub fn execute(
        &self,
        params: &JsonMap,
        cancel: Option<&CancelToken>,
    ) -> Result<JsonValue, String> {
        let error = match self.gateway(params, cancel) {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(error.message);
        }
        let message = format_gateway_error(&error);
        let mut details = error.details;
        details.insert("error".into(), JsonValue::from(error.code.unwrap_or("error")));
        Ok(text_result(message, JsonValue::Object(details)))
    }

    fn connect_eager(&self, name: &str, notify: Option<&NoticeSink>) {
        let Ok(connection) = self.connection_named(name) else {
            return;
        };
        let Err(error) = self.connect(&connection) else {
            return;
        };
        if error.code != Some("auth_required") || sync::lock(&self.state).closed {
            return;
        }
        if let Some(notify) = notify {
            notify(&error.message, "warning");
        }
    }

    fn entry_named(&self, name: &str) -> Result<ServerEntry, GatewayError> {
        let state = sync::lock(&self.state);
        if let Some(server) = state.servers.iter().find(|server| server.entry.name == name) {
            return Ok(server.entry.clone());
        }
        let names = format_server_names(&state.servers);
        Err(GatewayError::new(
            "server_not_found",
            format!("No MCP server \"{name}\". Servers: {names}"),
        ))
    }

    /// The server's connection (created when needed). Disabled servers have none.
    fn connection_named(&self, name: &str) -> Result<Arc<Connection>, GatewayError> {
        let entry = self.entry_named(name)?;
        if !entry.enabled() {
            return Err(GatewayError::new(
                "server_disabled",
                format!("MCP server \"{name}\" is disabled. Enable it with /mcp."),
            ));
        }
        let mut state = sync::lock(&self.state);
        let Some(server) = state
            .servers
            .iter_mut()
            .find(|server| server.entry.name == name)
        else {
            return Err(GatewayError::new(
                "server_not_found",
                format!("No MCP server \"{name}\""),
            ));
        };
        Ok(server
            .connection
            .get_or_insert_with(|| Connection::new(server.entry.clone(), self.options.env.clone()))
            .clone())
    }

    /// The connection, connected. Failures are gateway errors that say what to do next.
    fn connect(&self, connection: &Arc<Connection>) -> Result<(), GatewayError> {
        connection.get_client().map(drop).map_err(|error| {
            let name = connection.name().to_string();
            if connection.state() == ServerState::NeedsAuth {
                GatewayError::new("auth_required", error).with("server", name)
            } else {
                GatewayError::new(
                    "connect_failed",
                    format!("MCP server \"{name}\" could not be connected: {error}"),
                )
                .with("server", name)
            }
        })
    }

    fn connected(&self, name: &str) -> Result<Arc<Connection>, GatewayError> {
        let connection = self.connection_named(name)?;
        self.connect(&connection)?;
        Ok(connection)
    }

    fn enabled_servers(&self, only: Option<&str>) -> Result<Vec<ServerEntry>, GatewayError> {
        match only {
            Some(name) => Ok(vec![self.entry_named(name)?]),
            None => Ok(sync::lock(&self.state)
                .servers
                .iter()
                .filter(|server| server.entry.enabled())
                .map(|server| server.entry.clone())
                .collect()),
        }
    }

    /// Find a tool by the name the REPL lists (`<server>_<tool>`), by Pi's
    /// `mcp__<server>__<tool>`, or by the server's own name for it. The named or prefixed servers
    /// connect first, the rest only when the name is still unknown.
    fn find_tool(
        &self,
        name: &str,
        only: Option<&str>,
    ) -> Result<(Arc<Connection>, JsonValue), GatewayError> {
        let candidates = self.enabled_servers(only)?;
        let (prefixed, rest): (Vec<ServerEntry>, Vec<ServerEntry>) = candidates
            .into_iter()
            .partition(|server| is_prefixed_tool_name(&server.name, name));
        let prefixed_count = prefixed.len();
        let mut failure = None;

        for (index, entry) in prefixed.into_iter().chain(rest).enumerate() {
            let connection = match self.connected(&entry.name) {
                Ok(connection) => connection,
                Err(error) => {
                    record_primary_failure(only.is_some() || index < prefixed_count, error, &mut failure);
                    continue;
                }
            };
            if let Some(tool) = visible_tools(&entry, Some(&connection))
                .into_iter()
                .find(|tool| tool_name_matches(&entry.name, tool_name(tool), name))
            {
                return Ok((connection, tool));
            }
        }
        if let Some(failure) = failure {
            return Err(failure);
        }

        let on = only.map_or_else(Default::default, |server| format!(" on server \"{server}\""));
        let hint = "List tools with await mcp.tools(\"server\") or await mcp.search(\"words\").";
        Err(GatewayError::new(
            "tool_not_found",
            format!("Tool \"{name}\" not found{on}. {hint}"),
        )
        .with("requestedTool", name))
    }

    /// `status`: every server's state, tool count and last error, then the configuration errors.
    pub fn status(&self) -> JsonValue {
        let state = sync::lock(&self.state);
        let session_scoped = self.options.servers.is_some();
        let list: Vec<JsonValue> = state
            .servers
            .iter()
            .map(|server| server_status_item(server, session_scoped))
            .collect();

        let connected = list
            .iter()
            .filter(|server| server.get("status").and_then(JsonValue::as_str) == Some("connected"))
            .count();
        let mut lines = vec![format!(
            "MCP: {connected}/{} servers connected",
            list.len()
        )];
        for server in &list {
            lines.push(format_status_line(server));
        }
        lines.extend(state.config_errors.iter().cloned());

        let mut details = JsonMap::new();
        details.insert("mode".into(), JsonValue::from("status"));
        details.insert("servers".into(), JsonValue::Array(list));
        if !state.config_errors.is_empty() {
            let errors = state
                .config_errors
                .iter()
                .map(|err| JsonValue::from(err.as_str()))
                .collect();
            details.insert("configErrors".into(), JsonValue::Array(errors));
        }
        text_result(lines.join("\n"), JsonValue::Object(details))
    }

    fn gateway_instructions(&self, name: &str) -> Outcome {
        self.entry_named(name)?;
        let connection = self.connected(name)?;
        let instructions = connection
            .instructions()
            .unwrap_or_else(|| format!("MCP server \"{name}\" has no instructions."));
        Ok(text_result(
            instructions,
            json_object([
                ("mode", JsonValue::from("instructions")),
                ("server", JsonValue::from(name)),
            ]),
        ))
    }

    fn gateway_secondary(
        &self,
        params: &JsonMap,
        server_param: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Outcome {
        if let Some(name) = param(params, "instructions") {
            return self.gateway_instructions(name);
        }
        if let Some(uri) = param(params, "read") {
            return self.gateway_read(uri, server_param, cancel);
        }
        if let Some(resources) = params
            .get("resources")
            .filter(|val| jsrt::value::truthy(Some(val)))
        {
            return self.gateway_resources(resources, server_param, cancel);
        }
        if let Some(name) = server_param {
            return self.gateway_list_server(name);
        }
        Ok(self.status())
    }

    fn gateway(&self, params: &JsonMap, cancel: Option<&CancelToken>) -> Outcome {
        let server_param = param(params, "server");
        if let Some(tool) = param(params, "tool") {
            return self.gateway_call(params, server_param, tool, cancel);
        }
        if let Some(name) = param(params, "connect") {
            return self.gateway_connect(name);
        }
        if let Some(name) = param(params, "describe") {
            return self.gateway_describe(name, server_param);
        }
        if let Some(search) = params.get("search").filter(|val| !val.is_null()) {
            return self.gateway_search(params, search, server_param);
        }
        self.gateway_secondary(params, server_param, cancel)
    }

    /// `/mcp [status | reload | <action> <server>]` without a UI: the last notice it shows,
    /// `(message, level)`.
    pub fn command(&self, args: &str) -> Notice {
        let ui = Recorded::default();
        self.run_command(args, &ui);
        jsrt::sync::lock(&ui.notices).pop().unwrap_or_default()
    }

    /// The `/mcp` handler: status, reload, or an action on a server; without arguments in a client
    /// with dialogs, a menu (pick a server, then what to do with it). Every outcome is a notice.
    pub fn run_command(&self, args: &str, ui: &dyn CommandUi) {
        let words: Vec<&str> = args.split_whitespace().collect();
        let status = |gateway: &Self| Self::text_of(&gateway.status());
        let outcome = match words.as_slice() {
            [] => {
                let picked = if ui.has_ui() { self.menu(ui) } else { Ok(None) };
                picked.map(|text| Some(text.unwrap_or_else(|| status(self))))
            }
            ["status"] => Ok(Some(status(self))),
            ["reload"] => {
                self.reload();
                Ok(Some(status(self)))
            }
            [action, name] if COMMAND_ACTIONS.contains(action) => self
                .entry_named(name)
                .and_then(|_| self.action(action, name, ui))
                .map(Some),
            _ => return ui.notify(COMMAND_USAGE, "warning"),
        };

        match outcome {
            Ok(Some(text)) => ui.notify(&text, "info"),
            Ok(None) => {}
            Err(error) => ui.notify(&format!("MCP: {}", error.message), "error"),
        }
    }

    /// The status word `/mcp` shows for a server.
    fn status_named(&self, name: &str) -> String {
        let state = sync::lock(&self.state);
        state
            .servers
            .iter()
            .find(|server| server.entry.name == name)
            .map_or_else(Default::default, |server| status_of(&server.entry, server.connection.as_ref()))
    }

    /// `/mcp` without arguments in a client with dialogs.
    fn menu(&self, ui: &dyn CommandUi) -> Result<Option<String>, GatewayError> {
        let servers: Vec<(String, bool)> = sync::lock(&self.state)
            .servers
            .iter()
            .map(|server| {
                (
                    server.entry.name.clone(),
                    server.entry.config.contains_key("url"),
                )
            })
            .collect();
        if servers.is_empty() {
            return Ok(None);
        }

        let labels: Vec<String> = servers
            .iter()
            .map(|(name, _)| format!("{name} \u{2014} {}", self.status_named(name)))
            .collect();
        let Some(picked) = ui.select("MCP servers", &labels) else {
            return Ok(None);
        };
        let Some(index) = labels.iter().position(|label| *label == picked) else {
            return Ok(None);
        };

        let (name, http) = &servers[index];
        let state = self.status_named(name);
        let mut choices: Vec<(&str, &str)> = Vec::new();
        if state == "disabled" {
            choices.push(("Enable", "enable"));
        }
        if state != "disabled" && state != "connected" {
            choices.push(("Connect", "connect"));
        }
        if state == "connected" {
            choices.extend([
                ("Show tools", "tools"),
                ("Reconnect", "connect"),
                ("Disconnect", "disconnect"),
            ]);
        }
        if state != "disabled" && *http {
            choices.extend([("Sign in", "login"), ("Sign out", "logout")]);
        }
        if state != "disabled" {
            choices.push(("Disable", "disable"));
        }

        let options: Vec<String> = choices.iter().map(|(label, _)| (*label).to_string()).collect();
        let action = ui.select(&format!("{name} ({state})"), &options);
        match choices
            .iter()
            .find(|(label, _)| Some(*label) == action.as_deref())
        {
            Some((_, action)) => self.action(action, name, ui).map(Some),
            None => Ok(None),
        }
    }

    fn action(&self, action: &str, name: &str, ui: &dyn CommandUi) -> Result<String, GatewayError> {
        let entry = self.entry_named(name)?;
        match action {
            "connect" => {
                let mut params = JsonMap::new();
                params.insert("connect".into(), JsonValue::from(name));
                Ok(Self::text_of(&self.gateway(&params, None)?))
            }
            "disconnect" => Ok(self.disconnect(name)),
            "login" => self.sign_in(&entry, ui),
            "logout" => self.action_logout(name),
            "enable" | "disable" => self.action_set_enabled(&entry, name, action == "enable"),
            _ => self.action_list_tools(&entry, name),
        }
    }

    /// `/mcp login`: the browser sign-in of an OAuth server, then a reconnect with the new tokens.
    fn sign_in(&self, entry: &ServerEntry, ui: &dyn CommandUi) -> Result<String, GatewayError> {
        let name = entry.name.as_str();
        let connection = self.connection_named(name)?;
        let Some(url) = connection.oauth_url() else {
            return Ok(no_oauth_sign_in_message(entry));
        };
        drop(connection.get_client());
        let credentials = self
            .options
            .env
            .credentials
            .clone()
            .ok_or_else(|| GatewayError::other("MCP OAuth credentials are not available".into()))?;
        let settings = connection.oauth_settings().map_err(GatewayError::other)?;
        let prompt = Prompt {
            name,
            ui,
            open_url: self.options.open_url.clone(),
            hint: sign_in_hint(&self.options.env),
        };

        match crate::oauth::signin::sign_in(
            &url,
            &credentials.for_server(name, &url),
            &settings,
            connection.challenge().as_ref(),
            &prompt,
        ) {
            Ok(()) => {}
            Err(crate::oauth::OAuthError::Cancelled) => {
                return Ok(format!("Sign-in to \"{name}\" cancelled."));
            }
            Err(error) => return Err(GatewayError::other(error.to_string())),
        }

        connection.reconnect().map_err(GatewayError::other)?;
        Ok(format!(
            "Signed in to \"{name}\" ({} tools).",
            visible_tools(entry, Some(&connection)).len()
        ))
    }

    fn disconnect(&self, name: &str) -> String {
        let connection = sync::lock(&self.state)
            .servers
            .iter_mut()
            .find(|server| server.entry.name == name)
            .and_then(|server| server.connection.take());
        if let Some(connection) = connection {
            connection.close();
        }
        format!("Disconnected \"{name}\". The next call connects it again.")
    }

    /// The text of a gateway result (`textOf`).
    pub fn text_of(result: &JsonValue) -> String {
        text_of(
            result
                .get("content")
                .and_then(JsonValue::as_array)
                .map_or(&[], Vec::as_slice),
        )
    }
}

mod ops;

fn take_unchanged_connection(
    previous: &mut Vec<Server>,
    entry: &ServerEntry,
) -> Option<Arc<Connection>> {
    let serialized = JsonValue::Object(entry.config.clone()).to_string();
    let index = previous.iter().position(|server| {
        server.entry.name == entry.name
            && JsonValue::Object(server.entry.config.clone()).to_string() == serialized
    })?;
    previous.remove(index).connection
}

fn format_gateway_error(error: &GatewayError) -> String {
    match error.code {
        Some(_) => error.message.clone(),
        None => format!("Error: {}", error.message),
    }
}

fn format_server_names(servers: &[Server]) -> String {
    let names: Vec<&str> = servers
        .iter()
        .map(|server| server.entry.name.as_str())
        .collect();
    if names.is_empty() {
        "(none configured)".to_string()
    } else {
        names.join(", ")
    }
}

fn record_primary_failure(
    is_primary: bool,
    error: GatewayError,
    slot: &mut Option<GatewayError>,
) {
    if is_primary && slot.is_none() {
        *slot = Some(error);
    }
}

fn server_status_item(server: &Server, session_scoped: bool) -> JsonValue {
    let connection = server.connection.as_ref();
    let entry = &server.entry;
    let tool_count = match connection {
        Some(conn) if conn.state() == ServerState::Connected => {
            JsonValue::from(visible_tools(entry, connection).len())
        }
        _ => JsonValue::Null,
    };
    let transport = if entry.config.contains_key("url") {
        "http"
    } else {
        "stdio"
    };
    let scope = if session_scoped {
        "session"
    } else {
        entry.scope.as_str()
    };

    let mut item = JsonMap::new();
    item.insert("name".into(), JsonValue::from(entry.name.as_str()));
    item.insert("status".into(), JsonValue::from(status_of(entry, connection)));
    item.insert("toolCount".into(), tool_count);
    item.insert("transport".into(), JsonValue::from(transport));
    item.insert("scope".into(), JsonValue::from(scope));
    if !entry.enabled() {
        item.insert("disabled".into(), JsonValue::Bool(true));
    }
    if let Some(description) = entry
        .config
        .get("description")
        .and_then(JsonValue::as_str)
        .filter(|desc| !desc.is_empty())
    {
        item.insert("description".into(), JsonValue::from(description));
    }
    if let Some(error) = connection
        .and_then(|conn| conn.error())
        .filter(|err| !err.is_empty())
    {
        item.insert("error".into(), JsonValue::from(error));
    }
    JsonValue::Object(item)
}

fn format_status_line(server: &JsonValue) -> String {
    let count = server
        .get("toolCount")
        .and_then(JsonValue::as_u64)
        .map_or_else(Default::default, |num| format!(" ({num} tools)"));
    let error = server
        .get("error")
        .and_then(JsonValue::as_str)
        .map_or_else(Default::default, |err| format!(": {err}"));
    let name = server
        .get("name")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    let status = server
        .get("status")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    format!("{name}: {status}{count}{error}")
}

fn is_prefixed_tool_name(server: &str, name: &str) -> bool {
    name.starts_with(&format!("{server}_"))
        || name.starts_with(&format!("mcp__{}__", server.replace('-', "_")))
}

fn tool_name_matches(server: &str, tool: &str, name: &str) -> bool {
    if tool == name || display_name(server, tool) == name {
        return true;
    }
    let pi_name: String = format!("mcp__{server}__{tool}")
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    pi_name == name
}

fn no_oauth_sign_in_message(entry: &ServerEntry) -> String {
    let name = entry.name.as_str();
    let provider = entry
        .config
        .get("url")
        .and_then(|_| entry.config.get("auth")?.get("provider")?.as_str());
    match provider {
        Some(provider) => {
            format!("MCP server \"{name}\" uses the {provider} login: run /login {provider}.")
        }
        None => format!("MCP server \"{name}\" does not use OAuth sign-in."),
    }
}

/// `parseArgs`: an object, a JSON string encoding one, or nothing.
fn parse_args(args: Option<&JsonValue>) -> Result<JsonMap, GatewayError> {
    let parsed = match args {
        None => return Ok(JsonMap::new()),
        Some(JsonValue::String(text)) if text.is_empty() => return Ok(JsonMap::new()),
        Some(JsonValue::String(text)) => jsrt::json::parse(text).map_err(GatewayError::other)?,
        Some(other) => other.clone(),
    };
    match parsed {
        JsonValue::Object(map) => Ok(map),
        _ => Err(GatewayError::new(
            "invalid_args",
            "Invalid args: expected a JSON object".into(),
        )),
    }
}
