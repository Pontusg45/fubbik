use anyhow::{Context, Result, bail};
use reqwest::Method;
use serde_json::{Value, json};

mod api;
mod features;
mod protocol;
#[path = "tools/mod.rs"]
mod tool_groups;

use api::ApiClient;
pub use protocol::run;

const PROTOCOL_VERSION: &str = "2025-06-18";

/// Startup settings for [`Server`].
#[derive(Debug, Clone, Default)]
pub struct ServerOptions {
    /// Default space: a space id, or `"auto"` to detect it once from the
    /// process cwd (git remote + path, like `fubbik space current`).
    pub space: Option<String>,
    /// Agent identity sent as `X-Fubbik-Agent` so writes can be attributed.
    pub agent: Option<String>,
    /// Git branch override, sent as `X-Fubbik-Branch`. When unset the branch
    /// is detected from the process cwd (`git rev-parse --abbrev-ref HEAD`;
    /// a detached HEAD means no branch).
    pub branch: Option<String>,
}

pub struct Server {
    api: ApiClient,
    /// Space injected as `spaceId` into tools that accept one and were called
    /// without it. A caller passes `spaceId: "*"` to opt out.
    default_space: Option<String>,
    /// Pending `--space auto`, resolved by [`Server::resolve_auto_space`].
    auto_space: bool,
    /// Human-readable detail about how the default space was chosen.
    space_note: String,
    /// Enabled feature keys, fetched once on first use. `None` = unknown.
    capabilities: tokio::sync::OnceCell<Option<Vec<String>>>,
    /// Explicit `--branch`; skips cwd detection.
    branch_override: bool,
}

impl Server {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self::with_options(base_url, ServerOptions::default())
    }

    pub fn with_options(base_url: impl Into<String>, options: ServerOptions) -> Self {
        let clean = |value: Option<String>| {
            value
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let space = clean(options.space);
        let auto_space = space.as_deref() == Some("auto");
        let branch = clean(options.branch);
        let api = ApiClient::new(base_url).with_agent(clean(options.agent));
        api.set_branch(branch.clone());
        Self {
            api,
            branch_override: branch.is_some(),
            default_space: if auto_space { None } else { space },
            auto_space,
            space_note: String::new(),
            capabilities: tokio::sync::OnceCell::new(),
        }
    }

    /// Detects the git branch of the process cwd unless `--branch` was given.
    /// Detached HEAD, no git or no repo leave it unset.
    pub fn detect_branch(&mut self) {
        if self.branch_override {
            return;
        }
        let branch = std::process::Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .filter(|value| !value.is_empty() && value != "HEAD");
        self.api.set_branch(branch);
    }

    /// Resolves `--space auto` once, from the process cwd. On no match or an
    /// unreachable API the server simply runs unscoped (and says so in
    /// `whoami`), so a missing space never prevents the MCP server starting.
    pub async fn resolve_auto_space(&mut self) {
        if !self.auto_space {
            return;
        }
        self.auto_space = false;
        let cwd = std::env::current_dir()
            .ok()
            .map(|path| path.to_string_lossy().into_owned());
        let remote = std::process::Command::new("git")
            .args(["config", "--get", "remote.origin.url"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .filter(|value| !value.is_empty());
        match self
            .api
            .detect_space(cwd.as_deref(), remote.as_deref())
            .await
        {
            Ok(Some(space)) => {
                self.default_space = space.get("id").and_then(Value::as_str).map(str::to_string);
                self.space_note = format!(
                    "auto-detected from {}: {}",
                    cwd.as_deref().unwrap_or("?"),
                    space.get("name").and_then(Value::as_str).unwrap_or("?")
                );
            }
            Ok(None) => {
                self.space_note = format!(
                    "auto: no space matches {}; running unscoped",
                    cwd.as_deref().unwrap_or("?")
                );
            }
            Err(error) => {
                self.space_note = format!("auto: detection failed ({error}); running unscoped");
            }
        }
    }

    /// Applies the server's default space to a tool call: injects `spaceId`
    /// for tools whose schema has one when the caller omitted it, and strips
    /// the `"*"` opt-out sentinel.
    fn apply_default_space(&self, name: &str, mut arguments: Value) -> Value {
        let accepts_space = tools().iter().any(|tool| {
            tool["name"] == name && tool["inputSchema"]["properties"].get("spaceId").is_some()
        });
        if !accepts_space {
            return arguments;
        }
        // Mutating plan tools set a plan/task's own space; never default it.
        let inject_default = !matches!(name, "add_plan_task" | "update_plan_task");
        let Some(object) = arguments.as_object_mut() else {
            return arguments;
        };
        match object.get("spaceId").and_then(Value::as_str) {
            Some("*") => {
                object.remove("spaceId");
            }
            Some(_) => {}
            None if inject_default => {
                if let Some(space) = &self.default_space {
                    object.insert("spaceId".into(), json!(space));
                }
            }
            None => {}
        }
        arguments
    }

    fn instructions(&self) -> String {
        match &self.default_space {
            Some(space) => format!(
                "fubbik is scoped to space {space} by default; pass spaceId \"*\" to a tool to search all spaces. Call whoami for details."
            ),
            None => "fubbik is not scoped to a space; tools take an optional spaceId.".into(),
        }
    }

    fn whoami(&self) -> Value {
        json!({
            "server": "fubbik",
            "version": env!("CARGO_PKG_VERSION"),
            "defaultSpaceId": self.default_space,
            "spaceNote": if self.space_note.is_empty() { Value::Null } else { json!(self.space_note) },
            "agent": self.api.agent(),
            "branch": self.api.branch(),
            "runId": self.api.run_id(),
            "cwd": std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned()),
            "note": "Tools with a spaceId default to defaultSpaceId (global chunks are always included); pass spaceId \"*\" to search all spaces."
        })
    }

    async fn enabled_features(&self) -> Option<&[String]> {
        self.capabilities
            .get_or_init(|| self.api.capabilities())
            .await
            .as_deref()
    }

    pub async fn handle(&self, request: Value) -> Option<Value> {
        let id = request.get("id").cloned();
        let method = request.get("method").and_then(Value::as_str).unwrap_or("");
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));

        id.as_ref()?;
        let id = id.unwrap_or(Value::Null);
        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "fubbik", "version": env!("CARGO_PKG_VERSION") },
                "instructions": self.instructions()
            })),
            "ping" => Ok(json!({})),
            "tools/list" => {
                let enabled = self.enabled_features().await;
                let visible: Vec<Value> = tools()
                    .into_iter()
                    .filter(|tool| {
                        let name = tool["name"].as_str().unwrap_or("");
                        features::is_enabled(name, enabled)
                    })
                    .collect();
                Ok(json!({ "tools": visible }))
            }
            "tools/call" => self.call_tool(&params).await,
            _ => {
                return Some(error_response(
                    id,
                    -32601,
                    format!("method not found: {method}"),
                ));
            }
        };

        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => error_response(id, -32602, error.to_string()),
        })
    }

    async fn call_tool(&self, params: &Value) -> Result<Value> {
        let name = required_string(params, "name")?;
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !arguments.is_object() {
            bail!("arguments must be an object");
        }
        let arguments = self.apply_default_space(name, arguments);
        if !features::is_enabled(name, self.enabled_features().await)
            && let Some(key) = features::feature_for_tool(name)
        {
            return Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("feature \"{key}\" is disabled on this server")
                }],
                "isError": true
            }));
        }
        if matches!(
            name,
            "sync_claude_md"
                | "get_context"
                | "get_context_for_task"
                | "create_context_snapshot"
                | "get_context_snapshot"
        ) {
            return self.call_context_tool(name, &arguments).await;
        }
        if matches!(
            name,
            "list_requirements"
                | "create_requirement"
                | "update_requirement_status"
                | "suggest_requirements"
                | "create_requirements_batch"
        ) {
            return self.call_requirement_tool(name, &arguments).await;
        }
        if matches!(name, "add_task" | "list_tasks" | "complete_task") {
            return self.call_task_tool(name, &arguments).await;
        }
        if tool_groups::coordination::handles(name) {
            let result = tool_groups::coordination::call(&self.api, name, &arguments).await;
            // After joining a board, attribute this agent's later writes to the run.
            if name == "join_board"
                && let Ok(value) = &result
                && let Some(run_id) = value["structuredContent"]["id"].as_str()
            {
                self.api.set_run_id(Some(run_id.to_string()));
            }
            return result;
        }
        if tool_groups::plan::handles(name) {
            return tool_groups::plan::call(&self.api, name, &arguments).await;
        }
        if tool_groups::matrix::handles(name) {
            return tool_groups::matrix::call(&self.api, name, &arguments).await;
        }
        let value = match name {
            "search_chunks" => {
                let mut query = vec![(
                    "limit",
                    arguments
                        .get("limit")
                        .and_then(Value::as_u64)
                        .unwrap_or(10)
                        .to_string(),
                )];
                push_string_query(&mut query, &arguments, "query", "search");
                push_string_query(&mut query, &arguments, "spaceId", "spaceId");
                push_string_query(&mut query, &arguments, "tags", "tags");
                self.api.get("/api/chunks", &query).await?
            }
            "whoami" => self.whoami(),
            "get_chunk" => {
                let id = required_string(&arguments, "id")?;
                self.api.get(&format!("/api/chunks/{id}"), &[]).await?
            }
            "create_chunk" => {
                let mut body = arguments.clone();
                // Agent-written chunks are drafts needing review unless the
                // caller explicitly claims another origin.
                if body.get("origin").is_none_or(Value::is_null) {
                    body["origin"] = json!("ai");
                }
                if let Some(space_id) = body
                    .as_object_mut()
                    .and_then(|object| object.remove("spaceId"))
                {
                    body["spaceIds"] = json!([space_id]);
                }
                self.api.send(Method::POST, "/api/chunks", body).await?
            }
            "get_conventions" => {
                let mut query = vec![("limit", "100".into())];
                push_string_query(&mut query, &arguments, "spaceId", "spaceId");
                conventions(self.api.get("/api/chunks", &query).await?)
            }
            "get_requirements" => {
                let mut query = Vec::new();
                push_string_query(&mut query, &arguments, "spaceId", "spaceId");
                push_string_query(&mut query, &arguments, "status", "status");
                self.api.get("/api/requirements", &query).await?
            }
            "bind_branch_overlay" => {
                let branch = self.api.branch().ok_or_else(|| {
                    anyhow::anyhow!(
                        "no git branch detected (detached HEAD or not a repo); start the MCP server with --branch"
                    )
                })?;
                let space_id = required_string(&arguments, "spaceId").map_err(|_| {
                    anyhow::anyhow!("spaceId is required (no default space: start with --space)")
                })?;
                let name = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("branch: {branch}"));
                let body = json!({
                    "name": name,
                    "branch": branch,
                    "boundSpaceId": space_id,
                    "description": arguments.get("description").cloned().unwrap_or(Value::Null),
                });
                self.api.send(Method::POST, "/api/features", body).await?
            }
            "update_chunk" => {
                let id = required_string(&arguments, "id")?;
                let mut body = arguments.clone();
                body.as_object_mut()
                    .expect("arguments are an object")
                    .remove("id");
                self.api
                    .send(Method::PATCH, &format!("/api/chunks/{id}"), body)
                    .await?
            }
            "list_updates" => {
                required_string(&arguments, "tag")?;
                let mut query = Vec::new();
                push_string_query(&mut query, &arguments, "tag", "tag");
                push_string_query(&mut query, &arguments, "spaceId", "spaceId");
                push_string_query(&mut query, &arguments, "agent", "agent");
                self.api.get("/api/chunks/updates", &query).await?
            }
            "propose_chunk_update" => {
                let id = required_string(&arguments, "chunkId")?;
                let body = json!({
                    "changes": arguments.get("changes").cloned().unwrap_or_else(|| json!({})),
                    "reason": arguments.get("reason").cloned().unwrap_or(Value::Null)
                });
                self.api
                    .send(Method::POST, &format!("/api/chunks/{id}/proposals"), body)
                    .await?
            }
            "search_vocabulary" => {
                let space_id = required_string(&arguments, "spaceId")?;
                let value = self
                    .api
                    .get("/api/vocabulary", &[("spaceId", space_id.to_string())])
                    .await?;
                filter_vocabulary(value, arguments.get("category").and_then(Value::as_str))
            }
            _ => bail!("unknown tool: {name}"),
        };

        Ok(json!({
            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&value)? }],
            "structuredContent": value,
            "isError": false
        }))
    }

    async fn call_context_tool(&self, name: &str, arguments: &Value) -> Result<Value> {
        let text = match name {
            "sync_claude_md" => {
                let mut query = Vec::new();
                push_string_query(&mut query, arguments, "tag", "tag");
                push_string_query(&mut query, arguments, "spaceId", "spaceId");
                let data = self.api.get("/api/chunks/export/claude-md", &query).await?;
                let chunks = data.get("chunks").and_then(Value::as_u64).unwrap_or(0);
                if chunks == 0 {
                    let tag = arguments
                        .get("tag")
                        .and_then(Value::as_str)
                        .unwrap_or("claude-context");
                    format!(
                        "No chunks tagged \"{tag}\" found. Tag some chunks with \"{tag}\" to generate CLAUDE.md content."
                    )
                } else {
                    format!(
                        "Generated CLAUDE.md content ({chunks} chunks):\n\n{}",
                        data.get("content").and_then(Value::as_str).unwrap_or("")
                    )
                }
            }
            "get_context" => self.get_context(arguments).await?,
            "get_context_for_task" => self.get_context_for_task(arguments).await?,
            "create_context_snapshot" => {
                let data = self
                    .api
                    .send(Method::POST, "/api/context/snapshot", arguments.clone())
                    .await?;
                format!(
                    "Snapshot created.\nsnapshotId: {}\nchunks: {}\ntokens: {}\ncreatedAt: {}\n\nUse get_context_snapshot with this ID to retrieve the frozen content.",
                    json_scalar(&data, "snapshotId"),
                    json_scalar(&data, "chunkCount"),
                    json_scalar(&data, "tokenCount"),
                    json_scalar(&data, "createdAt")
                )
            }
            "get_context_snapshot" => {
                let snapshot_id = required_string(arguments, "snapshotId")?;
                let data = self
                    .api
                    .get(&format!("/api/context/snapshot/{snapshot_id}"), &[])
                    .await?;
                format_snapshot(&data)
            }
            _ => bail!("unknown context tool: {name}"),
        };
        Ok(text_result(text))
    }

    async fn call_requirement_tool(&self, name: &str, arguments: &Value) -> Result<Value> {
        let text = match name {
            "list_requirements" => {
                let mut query = Vec::new();
                push_string_query(&mut query, arguments, "status", "status");
                push_string_query(&mut query, arguments, "priority", "priority");
                push_string_query(&mut query, arguments, "spaceId", "spaceId");
                push_string_query(&mut query, arguments, "search", "search");
                let data = self.api.get("/api/requirements", &query).await?;
                let requirements = data
                    .get("requirements")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|requirement| {
                        json!({
                            "id": requirement.get("id").cloned().unwrap_or(Value::Null),
                            "title": requirement.get("title").cloned().unwrap_or(Value::Null),
                            "status": requirement.get("status").cloned().unwrap_or(Value::Null),
                            "priority": requirement.get("priority").cloned().unwrap_or(Value::Null),
                            "description": requirement.get("description").cloned().unwrap_or(Value::Null)
                        })
                    })
                    .collect::<Vec<_>>();
                serde_json::to_string_pretty(&json!({
                    "requirements": requirements,
                    "total": data.get("total").cloned().unwrap_or_else(|| json!(0))
                }))?
            }
            "create_requirement" => {
                required_string(arguments, "title")?;
                let steps = arguments
                    .get("steps")
                    .and_then(Value::as_array)
                    .filter(|steps| !steps.is_empty())
                    .context("steps must contain at least one Given/When/Then step")?;
                let mut body = arguments.clone();
                body["steps"] = Value::Array(steps.clone());
                let data = self
                    .api
                    .send(Method::POST, "/api/requirements", body)
                    .await?;
                let requirement = data.get("requirement").unwrap_or(&data);
                format!(
                    "Created requirement \"{}\" ({}). ID: {}",
                    json_scalar(requirement, "title"),
                    json_scalar(requirement, "status"),
                    json_scalar(requirement, "id")
                )
            }
            "update_requirement_status" => {
                let id = required_string(arguments, "requirementId")?;
                let status = required_string(arguments, "status")?;
                let data = self
                    .api
                    .send(
                        Method::PATCH,
                        &format!("/api/requirements/{id}/status"),
                        json!({"status": status}),
                    )
                    .await?;
                format!(
                    "Requirement \"{}\" status updated to {}. ID: {}",
                    json_scalar(&data, "title"),
                    json_scalar(&data, "status"),
                    json_scalar(&data, "id")
                )
            }
            "suggest_requirements" => {
                let mut query = Vec::new();
                push_string_query(&mut query, arguments, "focus", "focus");
                push_string_query(&mut query, arguments, "spaceId", "spaceId");
                let data = self
                    .api
                    .get("/api/requirements/suggest-context", &query)
                    .await?;
                format_suggestion_context(&data, optional_string(arguments, "focus"))
            }
            "create_requirements_batch" => {
                let requirements = arguments
                    .get("requirements")
                    .and_then(Value::as_array)
                    .filter(|requirements| !requirements.is_empty())
                    .context("requirements must contain at least one item")?;
                let mut body = arguments.clone();
                body["requirements"] = Value::Array(requirements.clone());
                let data = self
                    .api
                    .send(Method::POST, "/api/requirements/batch", body)
                    .await?;
                format_created_requirements(&data)
            }
            _ => bail!("unknown requirement tool: {name}"),
        };
        Ok(text_result(text))
    }

    async fn call_task_tool(&self, name: &str, arguments: &Value) -> Result<Value> {
        let text = match name {
            "add_task" => {
                let title = required_string(arguments, "title")?;
                let task = self
                    .api
                    .send(Method::POST, "/api/tasks", arguments.clone())
                    .await?;
                format!(
                    "Task created: \"{title}\" (ID: {})",
                    json_scalar(&task, "id")
                )
            }
            "list_tasks" => {
                let tasks = self.api.get("/api/tasks", &[]).await?;
                let tasks = tasks.as_array().map(Vec::as_slice).unwrap_or_default();
                if tasks.is_empty() {
                    "No open tasks".into()
                } else {
                    let list = tasks
                        .iter()
                        .map(|task| {
                            format!(
                                "- [{}] {} ({})",
                                json_scalar(task, "status"),
                                json_scalar(task, "title"),
                                json_scalar(task, "id")
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    format!("{} open task(s):\n{list}", tasks.len())
                }
            }
            "complete_task" => {
                let id = required_string(arguments, "taskId")?;
                self.api
                    .send(
                        Method::POST,
                        &format!("/api/tasks/{id}/complete"),
                        json!({"note": arguments.get("note").cloned().unwrap_or(Value::Null)}),
                    )
                    .await?;
                "Task completed".into()
            }
            _ => bail!("unknown task tool: {name}"),
        };
        Ok(text_result(text))
    }

    async fn get_context(&self, arguments: &Value) -> Result<String> {
        let plan_id = optional_string(arguments, "planId");
        let concept = optional_string(arguments, "concept");
        let file_path = optional_string(arguments, "filePath");
        let max_tokens = arguments
            .get("maxTokens")
            .and_then(Value::as_u64)
            .unwrap_or(8000)
            .to_string();
        let space_id = optional_string(arguments, "spaceId");
        let mut parts = Vec::new();

        if let Some(plan_id) = plan_id {
            let mut query = vec![
                ("planId", plan_id.to_string()),
                ("maxTokens", max_tokens.clone()),
                ("format", "structured-md".into()),
            ];
            push_optional_query(&mut query, "spaceId", space_id);
            parts.push(context_text(
                self.api.get("/api/context/for-plan", &query).await?,
            ));
            if let Some(file_path) = file_path {
                let mut query = vec![
                    ("paths", file_path.to_string()),
                    ("maxTokens", max_tokens),
                    ("format", "structured-md".into()),
                ];
                push_optional_query(&mut query, "spaceId", space_id);
                parts.push(context_text(
                    self.api.get("/api/context/for-files", &query).await?,
                ));
            }
        } else if let Some(concept) = concept {
            let mut query = vec![
                ("q", concept.to_string()),
                ("maxTokens", max_tokens),
                ("format", "structured-md".into()),
            ];
            push_optional_query(&mut query, "spaceId", space_id);
            parts.push(context_text(
                self.api.get("/api/context/about", &query).await?,
            ));
        } else if let Some(file_path) = file_path {
            let mut query = vec![
                ("paths", file_path.to_string()),
                ("maxTokens", max_tokens),
                ("format", "structured-md".into()),
            ];
            push_optional_query(&mut query, "spaceId", space_id);
            parts.push(context_text(
                self.api.get("/api/context/for-files", &query).await?,
            ));
        } else {
            return Ok("Provide at least one of: planId, concept, or filePath.".into());
        }

        Ok(parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n---\n\n"))
    }

    async fn get_context_for_task(&self, arguments: &Value) -> Result<String> {
        let plan_id = required_string(arguments, "planId")?;
        let task_id = required_string(arguments, "taskId")?;
        let max_tokens = arguments
            .get("maxTokens")
            .and_then(Value::as_u64)
            .unwrap_or(4000)
            .to_string();
        let detail = self.api.get(&format!("/api/plans/{plan_id}"), &[]).await?;
        let task = detail
            .get("tasks")
            .and_then(Value::as_array)
            .and_then(|tasks| {
                tasks
                    .iter()
                    .find(|task| task.get("id").and_then(Value::as_str) == Some(task_id))
            });
        let mut chunk_ids = Vec::new();
        if let Some(chunks) = task
            .and_then(|task| task.get("chunks"))
            .and_then(Value::as_array)
        {
            collect_chunk_ids(chunks, &mut chunk_ids);
        }
        if let Some(chunks) = detail
            .get("analyze")
            .and_then(|analyze| analyze.get("chunk"))
            .and_then(Value::as_array)
        {
            collect_chunk_ids(chunks, &mut chunk_ids);
        }
        chunk_ids.sort_unstable();
        chunk_ids.dedup();
        let context = context_text(
            self.api
                .get("/api/context/for-plan", &{
                    let mut query = vec![
                        ("planId", plan_id.to_string()),
                        ("maxTokens", max_tokens),
                        ("format", "structured-md".into()),
                    ];
                    if task.is_some() {
                        query.push(("taskId", task_id.to_string()));
                    }
                    query
                })
                .await?,
        );
        let header = if task.is_some() {
            format!(
                "# Context for Task: {task_id}\n\nRelevant chunk IDs: {}\n\n",
                if chunk_ids.is_empty() {
                    "none".into()
                } else {
                    chunk_ids.join(", ")
                }
            )
        } else {
            format!(
                "# Context for Plan: {plan_id}\n\nTask {task_id} not found — returning full plan context.\n\n"
            )
        };
        Ok(header + &context)
    }
}

fn required_string<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .with_context(|| format!("{field} must be a string"))
}

fn optional_string<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

fn push_optional_query(
    query: &mut Vec<(&'static str, String)>,
    parameter: &'static str,
    value: Option<&str>,
) {
    if let Some(value) = value {
        query.push((parameter, value.to_string()));
    }
}

fn context_text(value: Value) -> String {
    match value {
        Value::String(text) => text,
        Value::Object(object) => object
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

fn collect_chunk_ids(chunks: &[Value], ids: &mut Vec<String>) {
    ids.extend(chunks.iter().filter_map(|chunk| {
        chunk
            .get("chunkId")
            .and_then(Value::as_str)
            .map(str::to_string)
    }));
}

fn json_scalar(value: &Value, field: &str) -> String {
    match value.get(field) {
        Some(Value::String(value)) => value.clone(),
        Some(value) if !value.is_null() => value.to_string(),
        _ => String::new(),
    }
}

fn format_snapshot(data: &Value) -> String {
    let chunks = data
        .get("chunks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut lines = vec![
        format!("# Context Snapshot: {}", json_scalar(data, "id")),
        format!(
            "> Created: {} | Tokens: {} | Chunks: {}",
            json_scalar(data, "createdAt"),
            json_scalar(data, "tokenCount"),
            chunks.len()
        ),
        String::new(),
    ];
    for chunk in chunks {
        lines.push(format!(
            "## {} [{}]",
            json_scalar(chunk, "title"),
            json_scalar(chunk, "type")
        ));
        if let Some(content) = optional_string(chunk, "content").filter(|value| !value.is_empty()) {
            lines.extend([String::new(), content.to_string()]);
        }
        if let Some(rationale) =
            optional_string(chunk, "rationale").filter(|value| !value.is_empty())
        {
            lines.extend([String::new(), format!("**Rationale:** {rationale}")]);
        }
        lines.push(String::new());
    }
    lines.join("\n").trim_end().to_string()
}

fn format_suggestion_context(data: &Value, focus: Option<&str>) -> String {
    let mut lines = vec!["# Knowledge Base Context for Requirement Suggestions".to_string()];
    if let Some(focus) = focus {
        lines.extend([String::new(), format!("**Focus area:** {focus}")]);
    }
    lines.extend([String::new(), "## Existing Requirements".into()]);
    for use_case in array_field(data, "useCases") {
        lines.extend([
            String::new(),
            format!("### {}", json_scalar(use_case, "name")),
        ]);
        for requirement in array_field(use_case, "requirements") {
            lines.push(format!(
                "- [{}] {}",
                json_scalar(requirement, "status"),
                json_scalar(requirement, "title")
            ));
        }
    }
    let ungrouped = array_field(data, "ungroupedRequirements");
    if !ungrouped.is_empty() {
        lines.extend([String::new(), "### Ungrouped".into()]);
        for requirement in ungrouped {
            lines.push(format!(
                "- [{}] {}",
                json_scalar(requirement, "status"),
                json_scalar(requirement, "title")
            ));
        }
    }

    let gaps = array_field(data, "coverageGaps");
    if !gaps.is_empty() {
        lines.extend([
            String::new(),
            "## Uncovered Chunks (no requirements linked)".into(),
            String::new(),
        ]);
        for gap in gaps {
            lines.push(format!(
                "- {} ({})",
                json_scalar(gap, "title"),
                json_scalar(gap, "id")
            ));
        }
    }

    let health = data.get("healthIssueCounts").unwrap_or(&Value::Null);
    lines.extend([
        String::new(),
        "## Knowledge Health".into(),
        String::new(),
        format!(
            "- Orphan chunks (no connections): {}",
            json_scalar(health, "orphan")
        ),
        format!(
            "- Stale chunks (>30 days old, neighbors updated): {}",
            json_scalar(health, "stale")
        ),
        format!(
            "- Thin chunks (<100 chars): {}",
            json_scalar(health, "thin")
        ),
    ]);

    let relevant = array_field(data, "relevantChunks");
    if !relevant.is_empty() {
        lines.extend([String::new(), "## Relevant Chunks".into()]);
        for chunk in relevant {
            lines.extend([
                String::new(),
                format!(
                    "### {} ({})",
                    json_scalar(chunk, "title"),
                    json_scalar(chunk, "id")
                ),
                json_scalar(chunk, "content"),
            ]);
        }
    }

    lines.extend([
        String::new(),
        "---".into(),
        String::new(),
        "Based on this context, suggest new requirements organized into use cases.".into(),
        "For each requirement, provide: title, Given/When/Then steps, priority, and which use case it belongs to.".into(),
        "When ready, call `create_requirements_batch` to create the approved requirements.".into(),
    ]);
    lines.join("\n")
}

fn format_created_requirements(data: &Value) -> String {
    let mut lines = vec![format!(
        "# Created {} Requirements",
        json_scalar(data, "created")
    )];
    let use_cases = array_field(data, "useCasesCreated");
    if !use_cases.is_empty() {
        lines.extend([
            String::new(),
            format!(
                "**Use cases auto-created:** {}",
                use_cases
                    .iter()
                    .map(|use_case| json_scalar(use_case, "name"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ]);
    }
    lines.extend([
        String::new(),
        "## Requirements Created".into(),
        String::new(),
    ]);
    for requirement in array_field(data, "requirements") {
        lines.push(format!(
            "- {} ({})",
            json_scalar(requirement, "title"),
            json_scalar(requirement, "id")
        ));
    }
    lines.join("\n")
}

fn array_field<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn text_result(text: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn push_string_query(
    query: &mut Vec<(&'static str, String)>,
    arguments: &Value,
    argument: &str,
    parameter: &'static str,
) {
    if let Some(value) = arguments.get(argument).and_then(Value::as_str) {
        query.push((parameter, value.to_string()));
    }
}

fn conventions(value: Value) -> Value {
    let tags = [
        "convention",
        "conventions",
        "pattern",
        "patterns",
        "standard",
        "standards",
        "guideline",
        "guidelines",
        "rule",
        "rules",
        "best-practice",
        "best-practices",
    ];
    let chunks = value
        .get("chunks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Value::Array(
        chunks
            .into_iter()
            .filter(|chunk| {
                chunk.get("rationale").is_some_and(|value| !value.is_null())
                    || chunk
                        .get("tags")
                        .and_then(Value::as_array)
                        .is_some_and(|chunk_tags| {
                            chunk_tags.iter().any(|tag| {
                                tag.get("name").and_then(Value::as_str).is_some_and(|name| {
                                    tags.contains(&name.to_lowercase().as_str())
                                })
                            })
                        })
            })
            .collect(),
    )
}

fn filter_vocabulary(mut value: Value, category: Option<&str>) -> Value {
    let Some(category) = category else {
        return value;
    };
    let Some(entries) = value.get_mut("entries").and_then(Value::as_array_mut) else {
        return value;
    };
    entries.retain(|entry| {
        entry
            .get("category")
            .and_then(Value::as_str)
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(category))
    });
    value
}

pub(crate) fn error_response(id: Value, code: i64, message: String) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required, "additionalProperties": false })
}

pub fn tools() -> Vec<Value> {
    let mut tools = vec![
        tool(
            "search_chunks",
            "Search the fubbik knowledge base for chunks",
            object(
                json!({
                    "query": {"type":"string"}, "spaceId": {"type":"string"},
                    "tags": {"type":"string"}, "limit": {"type":"integer", "minimum":1}
                }),
                &[],
            ),
        ),
        tool(
            "whoami",
            "Show this MCP server's scope: default space, agent label, git branch, joined board run, working directory",
            object(json!({}), &[]),
        ),
        tool(
            "bind_branch_overlay",
            "Create a knowledge overlay bound to the current space and git branch. Afterwards update_chunk calls from this branch are written to the overlay instead of the base chunk (the response says writtenToFeature), and reads from this branch see them; other branches and main are unaffected. Opt-in: nothing is bound until you call this. Merge the feature (POST /api/features/{id}/merge) when the branch lands.",
            object(
                json!({
                    "spaceId": {"type":"string"},
                    "name": {"type":"string"},
                    "description": {"type":"string"}
                }),
                &[],
            ),
        ),
        tool(
            "get_chunk",
            "Get full details for a chunk, including its current `version` (pass it as expectedVersion to update_chunk)",
            object(json!({"id":{"type":"string"}}), &["id"]),
        ),
        tool(
            "create_chunk",
            "Create a knowledge chunk. By default the chunk is created with origin \"ai\" (a draft awaiting human review); pass origin \"human\" only when a person asked for it to be created already approved.",
            object(
                json!({
                    "title":{"type":"string"}, "content":{"type":"string"}, "type":{"type":"string"},
                    "tags":{"type":"array","items":{"type":"string"}}, "spaceId":{"type":"string"},
                    "updateTag":{"type":"string"},
                    "origin":{"type":"string","enum":["ai","human"],"description":"Defaults to \"ai\" (draft, needs review)."}
                }),
                &["title", "content"],
            ),
        ),
        tool(
            "get_conventions",
            "Get convention-related chunks",
            object(json!({"spaceId":{"type":"string"}}), &[]),
        ),
        tool(
            "get_requirements",
            "Get requirements for a space",
            object(
                json!({
                    "spaceId":{"type":"string"}, "status":{"type":"string"}
                }),
                &[],
            ),
        ),
        tool(
            "update_chunk",
            "Update a knowledge chunk directly. For substantive title/content edits to an existing chunk prefer propose_chunk_update, which goes through review instead of overwriting. Pass expectedVersion (the `version` from get_chunk) so a concurrent edit is detected: on a conflict error, re-read the chunk with get_chunk, merge your change into the latest content, and retry with the new version.",
            object(
                json!({
                    "id":{"type":"string"}, "title":{"type":"string"}, "content":{"type":"string"},
                    "type":{"type":"string"}, "rationale":{"type":"string"}, "updateTag":{"type":"string"},
                    "expectedVersion":{"type":"integer","minimum":1,"description":"The chunk version you read (get_chunk -> version). The update is rejected with a conflict if the chunk changed since."}
                }),
                &["id"],
            ),
        ),
        tool(
            "list_updates",
            "List tagged knowledge updates",
            object(
                json!({
                    "tag":{"type":"string"}, "spaceId":{"type":"string"},
                    "agent":{"type":"string","description":"Only updates written by this agent label"}
                }),
                &["tag"],
            ),
        ),
        tool(
            "propose_chunk_update",
            "Propose a chunk update for review",
            object(
                json!({
                    "chunkId":{"type":"string"}, "changes":{"type":"object"}, "reason":{"type":"string"}
                }),
                &["chunkId", "changes"],
            ),
        ),
        tool(
            "search_vocabulary",
            "Search controlled vocabulary",
            object(
                json!({
                    "spaceId":{"type":"string"}, "category":{"type":"string"}
                }),
                &["spaceId"],
            ),
        ),
        tool(
            "sync_claude_md",
            "Generate CLAUDE.md content from tagged chunks",
            object(
                json!({"tag":{"type":"string"}, "spaceId":{"type":"string"}}),
                &[],
            ),
        ),
        tool(
            "get_context",
            "Retrieve context for a plan, concept, or file",
            object(
                json!({
                    "planId":{"type":"string"}, "concept":{"type":"string"},
                    "filePath":{"type":"string"}, "maxTokens":{"type":"integer","minimum":1},
                    "spaceId":{"type":"string"}
                }),
                &[],
            ),
        ),
        tool(
            "get_context_for_task",
            "Get tightly scoped context for a task within a plan",
            object(
                json!({
                    "planId":{"type":"string"}, "taskId":{"type":"string"},
                    "maxTokens":{"type":"integer","minimum":1}
                }),
                &["planId", "taskId"],
            ),
        ),
        tool(
            "create_context_snapshot",
            "Freeze context into a persistent snapshot",
            object(
                json!({
                    "planId":{"type":"string"}, "taskId":{"type":"string"},
                    "filePaths":{"type":"array","items":{"type":"string"}},
                    "concept":{"type":"string"}, "maxTokens":{"type":"integer","minimum":1},
                    "spaceId":{"type":"string"}
                }),
                &[],
            ),
        ),
        tool(
            "get_context_snapshot",
            "Retrieve a frozen context snapshot",
            object(json!({"snapshotId":{"type":"string"}}), &["snapshotId"]),
        ),
        tool(
            "list_requirements",
            "List requirements with optional filters",
            object(
                json!({
                    "status":{"type":"string"}, "priority":{"type":"string"},
                    "spaceId":{"type":"string"}, "search":{"type":"string"}
                }),
                &[],
            ),
        ),
        tool(
            "create_requirement",
            "Create a requirement with Given/When/Then steps",
            object(
                json!({
                    "title":{"type":"string"}, "description":{"type":"string"},
                    "priority":{"type":"string","enum":["must","should","could","wont"]},
                    "steps":{"type":"array","minItems":1,"items": requirement_step_schema()},
                    "spaceId":{"type":"string"}
                }),
                &["title", "steps"],
            ),
        ),
        tool(
            "update_requirement_status",
            "Update a requirement status",
            object(
                json!({
                    "requirementId":{"type":"string"},
                    "status":{"type":"string","enum":["passing","failing","untested"]}
                }),
                &["requirementId", "status"],
            ),
        ),
        tool(
            "suggest_requirements",
            "Get knowledge context for suggesting requirements",
            object(
                json!({"focus":{"type":"string"}, "spaceId":{"type":"string"}}),
                &[],
            ),
        ),
        tool(
            "create_requirements_batch",
            "Create multiple requirements and resolve their use cases",
            object(
                json!({
                    "requirements":{
                        "type":"array", "minItems":1, "maxItems":50,
                        "items":{
                            "type":"object", "additionalProperties":false,
                            "properties":{
                                "title":{"type":"string"}, "description":{"type":"string"},
                                "steps":{"type":"array","minItems":1,"items":requirement_step_schema()},
                                "priority":{"type":"string","enum":["must","should","could","wont"]},
                                "useCaseId":{"type":"string"}, "useCaseName":{"type":"string"},
                                "parentUseCaseName":{"type":"string"}
                            },
                            "required":["title","steps"]
                        }
                    },
                    "spaceId":{"type":"string"}
                }),
                &["requirements"],
            ),
        ),
        tool(
            "add_task",
            "Add a quick task for tracking",
            object(
                json!({"title":{"type":"string"}, "description":{"type":"string"}}),
                &["title"],
            ),
        ),
        tool("list_tasks", "List open tasks", object(json!({}), &[])),
        tool(
            "complete_task",
            "Complete a task",
            object(
                json!({"taskId":{"type":"string"}, "note":{"type":"string"}}),
                &["taskId"],
            ),
        ),
    ];
    tools.extend(tool_groups::coordination::definitions());
    tools.extend(tool_groups::plan::definitions());
    tools.extend(tool_groups::matrix::definitions());
    tools
}

fn requirement_step_schema() -> Value {
    object(
        json!({
            "keyword":{"type":"string","enum":["given","when","then","and","but"]},
            "text":{"type":"string"}
        }),
        &["keyword", "text"],
    )
}

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({ "name": name, "description": description, "inputSchema": input_schema })
}

#[cfg(test)]
mod tests {
    use super::{Server, tools};
    use serde_json::json;
    use std::collections::BTreeSet;

    #[tokio::test]
    async fn initialize_negotiates_a_tools_capable_server() {
        // Given a Rust MCP server
        let server = Server::new("http://localhost:3000");
        // When a client initializes the protocol
        let response = server
            .handle(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
            .await
            .unwrap();
        // Then the server advertises the MCP tool capability
        assert_eq!(response["result"]["serverInfo"]["name"], "fubbik");
        assert_eq!(
            response["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
    }

    #[test]
    fn migrated_tool_catalog_has_unique_names_and_object_schemas() {
        // Given the migrated core, context, and requirement tool catalog
        let catalog = tools();
        // When its names and schemas are inspected
        let mut names = catalog
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        // Then all fifty-eight tools are unique and expose object schemas
        assert_eq!(count, 58);
        assert_eq!(names.len(), count);
        assert!(
            catalog
                .iter()
                .all(|tool| tool["inputSchema"]["type"] == "object")
        );
        let proposal = catalog
            .iter()
            .find(|tool| tool["name"] == "propose_chunk_update")
            .unwrap();
        assert_eq!(
            proposal["inputSchema"]["required"],
            json!(["chunkId", "changes"])
        );
        let vocabulary = catalog
            .iter()
            .find(|tool| tool["name"] == "search_vocabulary")
            .unwrap();
        assert_eq!(vocabulary["inputSchema"]["required"], json!(["spaceId"]));
        let create_requirement = catalog
            .iter()
            .find(|tool| tool["name"] == "create_requirement")
            .unwrap();
        assert_eq!(
            create_requirement["inputSchema"]["required"],
            json!(["title", "steps"])
        );
    }

    #[tokio::test]
    async fn search_chunks_calls_the_active_api() {
        // Given
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/api/chunks"))
            .and(wiremock::matchers::query_param("search", "rust"))
            .and(wiremock::matchers::query_param("limit", "5"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"chunks":[{"id":"chunk-1","title":"Rust"}],"total":1})),
            )
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        // When
        let response = server
            .handle(json!({
                "jsonrpc":"2.0", "id":2, "method":"tools/call",
                "params":{"name":"search_chunks","arguments":{"query":"rust","limit":5}}
            }))
            .await
            .unwrap();

        // Then
        assert_eq!(response["result"]["isError"], false);
        assert_eq!(
            response["result"]["structuredContent"]["chunks"][0]["id"],
            "chunk-1"
        );
    }

    #[tokio::test]
    async fn sync_claude_md_preserves_markdown_tool_output() {
        // Given
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/api/chunks/export/claude-md"))
            .and(wiremock::matchers::query_param("tag", "agent-context"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"content":"# Agent context","chunks":2})),
            )
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        // When
        let response = server
            .handle(json!({
                "jsonrpc":"2.0", "id":3, "method":"tools/call",
                "params":{"name":"sync_claude_md","arguments":{"tag":"agent-context"}}
            }))
            .await
            .unwrap();

        // Then
        assert_eq!(
            response["result"]["content"][0]["text"],
            "Generated CLAUDE.md content (2 chunks):\n\n# Agent context"
        );
        assert!(response["result"].get("structuredContent").is_none());
    }

    #[tokio::test]
    async fn concept_context_uses_the_active_semantic_endpoint() {
        // Given
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/api/context/about"))
            .and(wiremock::matchers::query_param("q", "authentication"))
            .and(wiremock::matchers::query_param("maxTokens", "1200"))
            .and(wiremock::matchers::query_param("format", "structured-md"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"content":"# Authentication"})),
            )
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        // When
        let response = server
            .handle(json!({
                "jsonrpc":"2.0", "id":4, "method":"tools/call",
                "params":{"name":"get_context","arguments":{"concept":"authentication","maxTokens":1200}}
            }))
            .await
            .unwrap();

        // Then
        assert_eq!(response["result"]["content"][0]["text"], "# Authentication");
    }

    #[tokio::test]
    async fn context_snapshot_creation_forwards_the_versioned_body() {
        // Given
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/api/context/snapshot"))
            .and(wiremock::matchers::body_json(json!({
                "planId":"plan-1", "taskId":"task-1", "maxTokens":3200
            })))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "snapshotId":"snapshot-1", "chunkCount":3, "tokenCount":900,
                "createdAt":"2026-09-24T10:00:00Z"
            })))
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        // When
        let response = server
            .handle(json!({
                "jsonrpc":"2.0", "id":5, "method":"tools/call",
                "params":{"name":"create_context_snapshot","arguments":{
                    "planId":"plan-1", "taskId":"task-1", "maxTokens":3200
                }}
            }))
            .await
            .unwrap();

        // Then
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("snapshotId: snapshot-1"));
        assert!(text.contains("chunks: 3"));
        assert!(text.contains("tokens: 900"));
    }

    #[tokio::test]
    async fn frozen_context_is_rendered_as_markdown() {
        // Given
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/api/context/snapshot/snapshot-1"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "id":"snapshot-1", "createdAt":"2026-09-24T10:00:00Z", "tokenCount":42,
                "chunks":[{"title":"Authentication", "type":"decision", "content":"Use sessions", "rationale":"Auditable"}]
            })))
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        // When
        let response = server
            .handle(json!({
                "jsonrpc":"2.0", "id":6, "method":"tools/call",
                "params":{"name":"get_context_snapshot","arguments":{"snapshotId":"snapshot-1"}}
            }))
            .await
            .unwrap();

        // Then
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("# Context Snapshot: snapshot-1"));
        assert!(text.contains("## Authentication [decision]"));
        assert!(text.contains("**Rationale:** Auditable"));
    }

    #[tokio::test]
    async fn requirement_status_uses_the_dedicated_status_endpoint() {
        // Given an API requirement that can transition to passing
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("PATCH"))
            .and(wiremock::matchers::path(
                "/api/requirements/requirement-1/status",
            ))
            .and(wiremock::matchers::body_json(json!({"status":"passing"})))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "id":"requirement-1", "title":"Login succeeds", "status":"passing"
            })))
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        // When the requirement status tool runs
        let response = server
            .handle(json!({
                "jsonrpc":"2.0", "id":7, "method":"tools/call",
                "params":{"name":"update_requirement_status","arguments":{
                    "requirementId":"requirement-1", "status":"passing"
                }}
            }))
            .await
            .unwrap();

        // Then it reports the updated requirement
        assert_eq!(
            response["result"]["content"][0]["text"],
            "Requirement \"Login succeeds\" status updated to passing. ID: requirement-1"
        );
    }

    #[tokio::test]
    async fn suggestion_context_is_rendered_from_the_backend_contract() {
        // Given suggestion context using the endpoint's healthIssueCounts contract
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/api/requirements/suggest-context",
            ))
            .and(wiremock::matchers::query_param("focus", "auth"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "useCases":[{"id":"uc-1","name":"Authentication","description":null,
                    "requirements":[{"id":"r-1","title":"Require MFA","status":"untested","priority":"must"}]}],
                "ungroupedRequirements":[{"id":"r-2","title":"Audit login","status":"failing","priority":null}],
                "coverageGaps":[{"id":"c-1","title":"Session expiry"}],
                "healthIssueCounts":{"orphan":2,"stale":1,"thin":3},
                "relevantChunks":[{"id":"c-2","title":"Auth policy","content":"Use MFA","type":"decision"}]
            })))
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        // When the suggestion tool requests a focused report
        let response = server
            .handle(json!({
                "jsonrpc":"2.0", "id":8, "method":"tools/call",
                "params":{"name":"suggest_requirements","arguments":{"focus":"auth"}}
            }))
            .await
            .unwrap();

        // Then the Markdown includes grouped, ungrouped, coverage, health, and chunk context
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("### Authentication"));
        assert!(text.contains("### Ungrouped"));
        assert!(text.contains("- Session expiry (c-1)"));
        assert!(text.contains("Orphan chunks (no connections): 2"));
        assert!(text.contains("### Auth policy (c-2)"));
    }

    #[tokio::test]
    async fn batch_creation_is_summarized_for_the_agent() {
        // Given an API that creates requirements and a use case in one batch
        let api = wiremock::MockServer::start().await;
        let request_body = json!({
            "requirements":[{
                "title":"Require MFA",
                "steps":[{"keyword":"given","text":"an account"}]
            }]
        });
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/api/requirements/batch"))
            .and(wiremock::matchers::body_json(request_body.clone()))
            .respond_with(wiremock::ResponseTemplate::new(201).set_body_json(json!({
                "created":1,
                "requirements":[{"id":"r-1","title":"Require MFA","useCaseId":"uc-1"}],
                "useCasesCreated":[{"id":"uc-1","name":"Authentication","parentId":null}]
            })))
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        // When the batch creation tool runs
        let response = server
            .handle(json!({
                "jsonrpc":"2.0", "id":9, "method":"tools/call",
                "params":{"name":"create_requirements_batch","arguments":request_body}
            }))
            .await
            .unwrap();

        // Then it names both the created use case and requirement
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("# Created 1 Requirements"));
        assert!(text.contains("**Use cases auto-created:** Authentication"));
        assert!(text.contains("- Require MFA (r-1)"));
    }

    #[tokio::test]
    async fn quick_task_tools_use_the_compatibility_queue() {
        // Given the quick-task API supports create, list, and complete
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/api/tasks"))
            .and(wiremock::matchers::body_json(json!({
                "title":"Review migration", "description":"Check parity"
            })))
            .respond_with(wiremock::ResponseTemplate::new(201).set_body_json(json!({
                "id":"task-1", "title":"Review migration", "status":"in_progress"
            })))
            .mount(&api)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/api/tasks"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!([{
                "id":"task-1", "title":"Review migration", "status":"in_progress"
            }])))
            .mount(&api)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/api/tasks/task-1/complete"))
            .and(wiremock::matchers::body_json(json!({"note":"Done"})))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "id":"task-1", "status":"completed"
            })))
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        // When an agent creates, lists, and completes the task
        let created = server
            .handle(json!({
                "jsonrpc":"2.0", "id":10, "method":"tools/call",
                "params":{"name":"add_task","arguments":{
                    "title":"Review migration", "description":"Check parity"
                }}
            }))
            .await
            .unwrap();
        let listed = server
            .handle(json!({
                "jsonrpc":"2.0", "id":11, "method":"tools/call",
                "params":{"name":"list_tasks","arguments":{}}
            }))
            .await
            .unwrap();
        let completed = server
            .handle(json!({
                "jsonrpc":"2.0", "id":12, "method":"tools/call",
                "params":{"name":"complete_task","arguments":{"taskId":"task-1","note":"Done"}}
            }))
            .await
            .unwrap();

        // Then every tool returns concise task-oriented output
        assert_eq!(
            created["result"]["content"][0]["text"],
            "Task created: \"Review migration\" (ID: task-1)"
        );
        assert_eq!(
            listed["result"]["content"][0]["text"],
            "1 open task(s):\n- [in_progress] Review migration (task-1)"
        );
        assert_eq!(completed["result"]["content"][0]["text"], "Task completed");
    }

    async fn server_with_features(
        features: Option<serde_json::Value>,
    ) -> (Server, wiremock::MockServer) {
        let mock = wiremock::MockServer::start().await;
        let template = match features {
            Some(features) => {
                wiremock::ResponseTemplate::new(200).set_body_json(json!({ "features": features }))
            }
            None => wiremock::ResponseTemplate::new(404),
        };
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/api/capabilities"))
            .respond_with(template)
            .mount(&mock)
            .await;
        (Server::new(mock.uri()), mock)
    }

    async fn listed_names(server: &Server) -> BTreeSet<String> {
        let response = server
            .handle(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .await
            .unwrap();
        response["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn disabled_group_tools_are_hidden() {
        // Given a server with plans and matrices switched off
        let (server, _mock) =
            server_with_features(Some(json!(["requirements", "coordination"]))).await;
        // When the client lists tools
        let names = listed_names(&server).await;
        // Then plan, task and matrix tools are gone but core and enabled tools remain
        for hidden in [
            "create_plan",
            "add_task",
            "get_context_for_task",
            "list_matrices",
        ] {
            assert!(!names.contains(hidden), "{hidden} should be hidden");
        }
        for shown in [
            "search_chunks",
            "get_context",
            "list_requirements",
            "join_board",
        ] {
            assert!(names.contains(shown), "{shown} should be listed");
        }
    }

    #[tokio::test]
    async fn calling_disabled_tool_names_the_feature() {
        // Given a server with matrices switched off
        let (server, _mock) = server_with_features(Some(json!(["plans"]))).await;
        // When a matrix tool is called
        let response = server
            .handle(json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"list_matrices","arguments":{}}
            }))
            .await
            .unwrap();
        // Then it is a tool error naming the feature
        assert_eq!(response["result"]["isError"], true);
        assert_eq!(
            response["result"]["content"][0]["text"],
            "feature \"matrices\" is disabled on this server"
        );
    }

    #[tokio::test]
    async fn capabilities_unreachable_keeps_all_tools() {
        // Given an old server without /api/capabilities
        let (server, _mock) = server_with_features(None).await;
        // When the client lists tools
        let names = listed_names(&server).await;
        // Then every tool is listed
        assert_eq!(names.len(), tools().len());
        // And an unreachable server behaves the same
        let down = Server::new("http://127.0.0.1:1");
        assert_eq!(listed_names(&down).await.len(), tools().len());
    }

    #[tokio::test]
    async fn capabilities_are_fetched_once() {
        // Given a server that reports its features
        let (server, mock) = server_with_features(Some(json!(["plans"]))).await;
        // When tools are listed twice
        listed_names(&server).await;
        listed_names(&server).await;
        // Then capabilities were requested a single time
        let requests = mock.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
    }
}

#[cfg(test)]
mod scope_tests {
    use super::{Server, ServerOptions};
    use serde_json::{Value, json};
    use wiremock::matchers::{body_partial_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn call(server: &Server, name: &str, arguments: Value) -> Value {
        server
            .handle(json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":name,"arguments":arguments}
            }))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn list_agent_profiles_calls_the_api() {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/agent-profiles"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"profiles":[
                {"name":"sonnet","command":"x {prompt_file}","description":null,"strengths":["implement"],"cost":1,"maxParallel":3}
            ]})))
            .expect(1)
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        let result = call(&server, "list_agent_profiles", json!({})).await;

        assert_eq!(result["result"]["isError"], false);
        assert_eq!(
            result["result"]["structuredContent"]["profiles"][0]["name"],
            "sonnet"
        );
    }

    #[tokio::test]
    async fn create_chunk_defaults_origin_to_ai_but_honours_an_explicit_origin() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chunks"))
            .and(body_partial_json(json!({"origin":"ai"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":"a"})))
            .expect(1)
            .mount(&api)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/chunks"))
            .and(body_partial_json(json!({"origin":"human"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":"h"})))
            .expect(1)
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        let default = call(&server, "create_chunk", json!({"title":"t","content":"c"})).await;
        let explicit = call(
            &server,
            "create_chunk",
            json!({"title":"t","content":"c","origin":"human"}),
        )
        .await;

        assert_eq!(default["result"]["structuredContent"]["id"], "a");
        assert_eq!(explicit["result"]["structuredContent"]["id"], "h");
    }

    #[tokio::test]
    async fn update_chunk_passes_expected_version_and_surfaces_a_conflict() {
        let api = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/api/chunks/c1"))
            .and(body_partial_json(
                json!({"expectedVersion":3,"content":"x"}),
            ))
            .respond_with(
                ResponseTemplate::new(409).set_body_json(json!({"message":"currentVersion 4"})),
            )
            .mount(&api)
            .await;
        let server = Server::new(api.uri());

        let response = call(
            &server,
            "update_chunk",
            json!({"id":"c1","content":"x","expectedVersion":3}),
        )
        .await;

        let message = response["error"]["message"].as_str().unwrap();
        assert!(message.contains("409") && message.contains("currentVersion 4"));
    }

    #[tokio::test]
    async fn default_space_is_injected_unless_the_caller_passes_one_or_star() {
        let api = MockServer::start().await;
        for (space, hits) in [("proj", 1u64), ("other", 1)] {
            Mock::given(method("GET"))
                .and(path("/api/chunks"))
                .and(query_param("spaceId", space))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"chunks":[]})))
                .expect(hits)
                .mount(&api)
                .await;
        }
        // The `*` call must reach the API with no spaceId at all.
        Mock::given(method("GET"))
            .and(path("/api/chunks"))
            .and(query_param("search", "all"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"chunks":[]})))
            .mount(&api)
            .await;
        let server = Server::with_options(
            api.uri(),
            ServerOptions {
                space: Some("proj".into()),
                agent: None,
                branch: None,
            },
        );

        call(&server, "search_chunks", json!({"query":"a"})).await;
        call(
            &server,
            "search_chunks",
            json!({"query":"b","spaceId":"other"}),
        )
        .await;
        call(
            &server,
            "search_chunks",
            json!({"query":"all","spaceId":"*"}),
        )
        .await;

        let requests = api.received_requests().await.unwrap();
        let star = requests
            .iter()
            .find(|r| r.url.query().unwrap_or("").contains("search=all"))
            .unwrap();
        assert!(!star.url.query().unwrap().contains("spaceId"));
    }

    #[tokio::test]
    async fn claim_next_task_gets_the_default_space_but_task_writes_do_not() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/plans/p1/board/claim-next"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"claim":null,"task":null})),
            )
            .mount(&api)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/plans/p1/tasks/t1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"t1"})))
            .mount(&api)
            .await;
        let server = Server::with_options(
            api.uri(),
            ServerOptions {
                space: Some("proj".into()),
                agent: None,
                branch: None,
            },
        );

        call(
            &server,
            "claim_next_task",
            json!({"planId":"p1","runId":"r1"}),
        )
        .await;
        call(
            &server,
            "claim_next_task",
            json!({"planId":"p1","runId":"r1","spaceId":"*"}),
        )
        .await;
        call(
            &server,
            "update_plan_task",
            json!({"planId":"p1","taskId":"t1","title":"x"}),
        )
        .await;

        let requests = api.received_requests().await.unwrap();
        let bodies: Vec<serde_json::Value> = requests
            .iter()
            .filter_map(|r| serde_json::from_slice(&r.body).ok())
            .collect();
        assert_eq!(bodies[0]["spaceId"], "proj");
        assert!(bodies[1].get("spaceId").is_none());
        assert!(bodies[2].get("spaceId").is_none());
    }

    #[tokio::test]
    async fn create_chunk_gets_the_default_space_as_space_ids() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chunks"))
            .and(body_partial_json(json!({"spaceIds":["proj"]})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":"a"})))
            .expect(1)
            .mount(&api)
            .await;
        let server = Server::with_options(
            api.uri(),
            ServerOptions {
                space: Some("proj".into()),
                agent: None,
                branch: None,
            },
        );
        let response = call(&server, "create_chunk", json!({"title":"t","content":"c"})).await;
        assert_eq!(response["result"]["isError"], false);
    }

    #[tokio::test]
    async fn branch_is_sent_as_a_header_and_whoami_reports_it() {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/chunks/c1"))
            .and(wiremock::matchers::header("x-fubbik-branch", "feat/x"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"chunk":{"id":"c1"}})))
            .expect(1)
            .mount(&api)
            .await;
        let server = Server::with_options(
            api.uri(),
            ServerOptions {
                branch: Some(" feat/x ".into()),
                ..Default::default()
            },
        );
        let response = call(&server, "get_chunk", json!({"id":"c1"})).await;
        assert_eq!(response["result"]["isError"], false);
        let whoami = call(&server, "whoami", json!({})).await;
        assert_eq!(whoami["result"]["structuredContent"]["branch"], "feat/x");
    }

    #[tokio::test]
    async fn bind_branch_overlay_creates_a_bound_feature() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/features"))
            .and(body_partial_json(
                json!({"branch":"feat/x","boundSpaceId":"sp1","name":"branch: feat/x"}),
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":"f1"})))
            .expect(1)
            .mount(&api)
            .await;
        let server = Server::with_options(
            api.uri(),
            ServerOptions {
                space: Some("sp1".into()),
                branch: Some("feat/x".into()),
                ..Default::default()
            },
        );
        let response = call(&server, "bind_branch_overlay", json!({})).await;
        assert_eq!(response["result"]["isError"], false);
    }

    #[tokio::test]
    async fn auto_space_resolves_from_the_api_and_whoami_reports_it() {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/spaces/detect"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"id":"sp1","name":"Fubbik"})),
            )
            .mount(&api)
            .await;
        let mut server = Server::with_options(
            api.uri(),
            ServerOptions {
                space: Some("auto".into()),
                branch: None,
                agent: Some("codex".into()),
            },
        );
        server.resolve_auto_space().await;

        let whoami = call(&server, "whoami", json!({})).await;

        let info = &whoami["result"]["structuredContent"];
        assert_eq!(info["defaultSpaceId"], "sp1");
        assert_eq!(info["agent"], "codex");
        let init = server
            .handle(json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{}}))
            .await
            .unwrap();
        assert!(
            init["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("sp1")
        );
    }

    #[tokio::test]
    async fn auto_space_with_no_match_runs_unscoped() {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/spaces/detect"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&api)
            .await;
        let mut server = Server::with_options(
            api.uri(),
            ServerOptions {
                space: Some("auto".into()),
                agent: None,
                branch: None,
            },
        );
        server.resolve_auto_space().await;
        let whoami = call(&server, "whoami", json!({})).await;
        assert_eq!(
            whoami["result"]["structuredContent"]["defaultSpaceId"],
            Value::Null
        );
    }

    #[tokio::test]
    async fn agent_header_is_sent_and_the_run_id_follows_join_board() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/plans/p1/board/runs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"run-9"})))
            .mount(&api)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/chunks/c1"))
            .and(header("x-fubbik-agent", "codex"))
            .and(header("x-fubbik-run", "run-9"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"c1"})))
            .expect(1)
            .mount(&api)
            .await;
        let server = Server::with_options(
            api.uri(),
            ServerOptions {
                space: None,
                branch: None,
                agent: Some("codex".into()),
            },
        );

        call(
            &server,
            "join_board",
            json!({"planId":"p1","handle":"codex"}),
        )
        .await;
        let response = call(&server, "update_chunk", json!({"id":"c1","title":"x"})).await;

        assert_eq!(response["result"]["isError"], false);
    }
}
