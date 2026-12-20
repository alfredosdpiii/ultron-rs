use super::*;

impl Gateway {
    pub(super) fn gateway_call(
        &self,
        params: &JsonMap,
        server_param: Option<&str>,
        tool: &str,
        cancel: Option<&CancelToken>,
    ) -> Outcome {
        let args = parse_args(params.get("args"))?;
        let (connection, found) = self.find_tool(tool, server_param)?;
        self.connect(&connection)?;

        let original = tool_name(&found).to_string();
        let result = connection
            .call_tool(&original, &args, cancel)
            .map_err(GatewayError::other)?;
        let converted = convert_mcp_result(
            connection.name(),
            &original,
            &result,
            connection.has_listed_resources(),
            &save_to_temp_file,
        );

        let mut details = JsonMap::new();
        details.insert("mode".into(), JsonValue::from("call"));
        details.insert("server".into(), JsonValue::from(connection.name()));
        details.insert("tool".into(), JsonValue::from(original));
        if let Some(structured) = result.get("structuredContent") {
            details.insert("structuredContent".into(), structured.clone());
        }
        if converted.get("isError").and_then(JsonValue::as_bool) == Some(true) {
            details.insert("error".into(), JsonValue::from("tool_error"));
        }

        let content = converted
            .get("content")
            .cloned()
            .unwrap_or_else(|| JsonValue::Array(Vec::new()));
        Ok(json_object([
            ("content", content),
            ("details", JsonValue::Object(details)),
        ]))
    }

    pub(super) fn gateway_connect(&self, name: &str) -> Outcome {
        let connection = self.connection_named(name)?;
        if connection.state() == ServerState::Connected {
            connection.reconnect().map_err(GatewayError::other)?;
        } else {
            self.connect(&connection)?;
        }
        let entry = self.entry_named(name)?;
        let count = visible_tools(&entry, Some(&connection)).len();
        Ok(text_result(
            format!("Connected to {name} ({count} tools)."),
            json_object([
                ("mode", JsonValue::from("connect")),
                ("server", JsonValue::from(name)),
            ]),
        ))
    }

    pub(super) fn gateway_describe(&self, name: &str, server_param: Option<&str>) -> Outcome {
        let (connection, tool) = self.find_tool(name, server_param)?;
        let server = connection.name();
        let original = tool_name(&tool);
        let description = tool
            .get("description")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();

        let mut described = JsonMap::new();
        described.insert("name".into(), JsonValue::from(display_name(server, original)));
        described.insert("originalName".into(), JsonValue::from(original));
        described.insert("description".into(), JsonValue::from(description));
        if let Some(schema) = tool.get("inputSchema") {
            described.insert("inputSchema".into(), schema.clone());
        }
        if let Some(schema) = tool.get("outputSchema") {
            described.insert("outputSchema".into(), schema.clone());
        }

        Ok(text_result(
            format!(
                "{}\nServer: {server}\n\n{description}\n\nParameters (JSON schema):\n{}",
                display_name(server, original),
                pretty(tool.get("inputSchema"))
            ),
            json_object([
                ("mode", JsonValue::from("describe")),
                ("tool", JsonValue::Object(described)),
                ("server", JsonValue::from(server)),
            ]),
        ))
    }

    pub(super) fn gateway_search(
        &self,
        params: &JsonMap,
        search: &JsonValue,
        server_param: Option<&str>,
    ) -> Outcome {
        let words: Vec<String> = search
            .as_str()
            .unwrap_or_default()
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();

        let mut matches: Vec<(u32, String, String, String)> = Vec::new();
        for entry in self.enabled_servers(server_param)? {
            let Ok(connection) = self.connected(&entry.name) else {
                continue;
            };
            collect_search_matches(&words, &entry, &connection, &mut matches);
        }

        matches.sort_by(|lhs, rhs| {
            rhs.0
                .cmp(&lhs.0)
                .then_with(|| jsrt::collate::locale_compare(&lhs.2, &rhs.2))
        });
        let limit = params
            .get("limit")
            .and_then(JsonValue::as_f64)
            .filter(|limit| *limit > 0.0)
            .map_or(20, |limit| limit.trunc() as usize);
        let limited: Vec<&(u32, String, String, String)> = matches.iter().take(limit).collect();

        let mut lines = vec![format!("Found {} tools", matches.len())];
        lines.extend(limited.iter().map(|hit| format!("{}: {}", hit.2, hit.3)));
        let listed: Vec<JsonValue> = limited
            .iter()
            .map(|hit| {
                json_object([
                    ("server", JsonValue::from(hit.1.as_str())),
                    ("tool", JsonValue::from(hit.2.as_str())),
                    ("score", JsonValue::from(hit.0)),
                    ("description", JsonValue::from(hit.3.as_str())),
                ])
            })
            .collect();

        Ok(text_result(
            lines.join("\n"),
            json_object([
                ("mode", JsonValue::from("search")),
                ("matches", JsonValue::Array(listed)),
                ("count", JsonValue::from(matches.len())),
            ]),
        ))
    }

    pub(super) fn gateway_read(
        &self,
        uri: &str,
        server_param: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Outcome {
        let Some(name) = server_param else {
            return Err(GatewayError::new(
                "invalid_args",
                "Reading a resource needs the server name".into(),
            ));
        };
        self.entry_named(name)?;
        let connection = self.connected(name)?;

        let result = connection
            .read_resource(uri, cancel)
            .map_err(GatewayError::other)?;

        let blocks: Vec<JsonValue> = result
            .get("contents")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
            .map(|resource| {
                json_object([
                    ("type", JsonValue::from("resource")),
                    ("resource", resource.clone()),
                ])
            })
            .collect();

        let content = to_model_content(name, &blocks, false, &save_to_temp_file);
        Ok(json_object([
            ("content", JsonValue::Array(content)),
            (
                "details",
                json_object([
                    ("mode", JsonValue::from("read")),
                    ("server", JsonValue::from(name)),
                    ("uri", JsonValue::from(uri)),
                ]),
            ),
        ]))
    }

    pub(super) fn gateway_resources(
        &self,
        resources: &JsonValue,
        server_param: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Outcome {
        let only = resources.as_str().or(server_param);
        let (mut found, mut templates, mut errors) = (Vec::new(), Vec::new(), Vec::new());

        for entry in self.enabled_servers(only)? {
            match self.fetch_server_resources(&entry.name, cancel) {
                Ok((items, list)) => {
                    append_listed_resources(&entry.name, &items, &mut found);
                    append_listed_resources(&entry.name, &list, &mut templates);
                }
                Err(error) => errors.push(resource_error_entry(&entry.name, error.message)),
            }
        }

        let mut details = JsonMap::new();
        details.insert("mode".into(), JsonValue::from("resources"));
        details.insert("resources".into(), JsonValue::Array(found.clone()));
        details.insert("resourceTemplates".into(), JsonValue::Array(templates.clone()));
        if !errors.is_empty() {
            details.insert("errors".into(), JsonValue::Array(errors));
        }

        Ok(text_result(
            format!(
                "{} resources, {} resource templates",
                found.len(),
                templates.len()
            ),
            JsonValue::Object(details),
        ))
    }

    pub(super) fn gateway_list_server(&self, name: &str) -> Outcome {
        let entry = self.entry_named(name)?;
        let connection = self.connected(name)?;
        let tools: Vec<String> = visible_tools(&entry, Some(&connection))
            .iter()
            .map(|tool| display_name(name, tool_name(tool)))
            .collect();

        let tool_values: Vec<JsonValue> = tools
            .iter()
            .map(|item| JsonValue::from(item.as_str()))
            .collect();

        Ok(text_result(
            format!("{name} ({} tools)\n{}", tools.len(), tools.join("\n")),
            json_object([
                ("mode", JsonValue::from("list")),
                ("server", JsonValue::from(name)),
                ("tools", JsonValue::Array(tool_values)),
                ("count", JsonValue::from(tools.len())),
            ]),
        ))
    }

    pub(super) fn action_logout(&self, name: &str) -> Result<String, GatewayError> {
        let connection = self.connection_named(name)?;
        let removed = match (connection.oauth_url(), &self.options.env.credentials) {
            (Some(url), Some(credentials)) => credentials
                .remove(name, &url)
                .map_err(|error| GatewayError::other(error.to_string()))?,
            _ => false,
        };
        connection.sign_out();
        Ok(if removed {
            format!("Signed out of \"{name}\".")
        } else {
            format!("No stored credentials for \"{name}\".")
        })
    }

    pub(super) fn action_set_enabled(
        &self,
        entry: &ServerEntry,
        name: &str,
        enabled: bool,
    ) -> Result<String, GatewayError> {
        if self.options.servers.is_none() {
            crate::edit::update_server_enabled(Path::new(&entry.source), name, enabled)
                .map_err(GatewayError::other)?;
        }
        if !enabled {
            self.disconnect(name);
        }
        if let Some(server) = sync::lock(&self.state)
            .servers
            .iter_mut()
            .find(|server| server.entry.name == name)
        {
            set_enabled_flag(&mut server.entry.config, enabled);
        }
        let verb = if enabled { "Enabled" } else { "Disabled" };
        let place = match self.options.servers {
            None => format!(" in {}", entry.source),
            Some(_) => " for this session".into(),
        };
        Ok(format!("{verb} \"{name}\"{place}."))
    }

    pub(super) fn action_list_tools(
        &self,
        entry: &ServerEntry,
        name: &str,
    ) -> Result<String, GatewayError> {
        let connection = self.connected(name)?;
        let tools = visible_tools(entry, Some(&connection));
        let mut lines = vec![format!("{name}: {} tools", tools.len())];
        lines.extend(tools.iter().map(|tool| {
            let summary = first_line(
                tool.get("description")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default(),
            );
            format!("  {}: {summary}", display_name(name, tool_name(tool)))
        }));
        Ok(lines.join("\n"))
    }

    fn fetch_server_resources(
        &self,
        name: &str,
        cancel: Option<&CancelToken>,
    ) -> Result<(Vec<JsonValue>, Vec<JsonValue>), GatewayError> {
        let connection = self.connected(name)?;
        let items = connection
            .all_resources(cancel)
            .map_err(GatewayError::other)?;
        let templates = connection
            .all_resource_templates(cancel)
            .map_err(GatewayError::other)?;
        Ok((items, templates))
    }
}

fn collect_search_matches(
    words: &[String],
    entry: &ServerEntry,
    connection: &Arc<Connection>,
    matches: &mut Vec<(u32, String, String, String)>,
) {
    for tool in visible_tools(entry, Some(connection)) {
        let score = if words.is_empty() {
            1
        } else {
            search_score(words, entry, &tool)
        };
        if score == 0 {
            continue;
        }
        let summary = first_line(
            tool.get("description")
                .and_then(JsonValue::as_str)
                .unwrap_or_default(),
        )
        .to_string();
        matches.push((
            score,
            entry.name.clone(),
            display_name(&entry.name, tool_name(&tool)),
            summary,
        ));
    }
}

fn append_listed_resources(server: &str, items: &[JsonValue], out: &mut Vec<JsonValue>) {
    out.extend(
        items
            .iter()
            .filter(|item| !is_mcp_app_resource(item))
            .map(|item| listed(server, item)),
    );
}

fn resource_error_entry(server: &str, message: String) -> JsonValue {
    json_object([
        ("server", JsonValue::from(server)),
        ("error", JsonValue::from(message)),
    ])
}

fn set_enabled_flag(config: &mut JsonMap, enabled: bool) {
    if enabled {
        config.remove("enabled");
    } else {
        config.insert("enabled".into(), JsonValue::Bool(false));
    }
}
