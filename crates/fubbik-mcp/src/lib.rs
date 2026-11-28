use anyhow::{Context, Result, bail};
use reqwest::Method;
use serde_json::{Value, json};

mod api;
mod args;
mod catalog;
mod features;
mod format;
mod protocol;
#[path = "tools/mod.rs"]
mod tool_groups;

use api::ApiClient;
use args::*;
pub use catalog::tools;
use format::*;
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

pub(crate) fn error_response(id: Value, code: i64, message: String) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod tests;
