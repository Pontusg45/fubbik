use anyhow::{Context, Result, bail};
use reqwest::Method;
use serde_json::Value;

pub(crate) struct ApiClient {
    base: String,
    http: reqwest::Client,
    /// Sent as `X-Fubbik-Agent` on every request so chunk writes are
    /// attributed to this agent.
    agent: Option<String>,
    /// Sent as `X-Fubbik-Run` once the agent has joined a board.
    run_id: std::sync::Mutex<Option<String>>,
    /// Sent as `X-Fubbik-Branch`: the git branch of the working directory.
    /// Only matters when a feature overlay is bound to (space, branch).
    branch: std::sync::Mutex<Option<String>>,
}

impl ApiClient {
    pub(crate) fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            http: reqwest::Client::new(),
            agent: None,
            run_id: std::sync::Mutex::new(None),
            branch: std::sync::Mutex::new(None),
        }
    }

    pub(crate) fn with_agent(mut self, agent: Option<String>) -> Self {
        self.agent = agent;
        self
    }

    pub(crate) fn set_run_id(&self, run_id: Option<String>) {
        *self.run_id.lock().unwrap_or_else(|e| e.into_inner()) = run_id;
    }

    pub(crate) fn set_branch(&self, branch: Option<String>) {
        *self.branch.lock().unwrap_or_else(|e| e.into_inner()) = branch;
    }

    pub(crate) fn branch(&self) -> Option<String> {
        self.branch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn agent(&self) -> Option<&str> {
        self.agent.as_deref()
    }

    pub(crate) fn run_id(&self) -> Option<String> {
        self.run_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Adds the agent-attribution headers, when this server has an identity.
    fn attribute(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut request = request;
        if let Some(agent) = &self.agent {
            request = request.header("X-Fubbik-Agent", agent);
        }
        if let Some(run_id) = self.run_id() {
            request = request.header("X-Fubbik-Run", run_id);
        }
        if let Some(branch) = self.branch() {
            request = request.header("X-Fubbik-Branch", branch);
        }
        request
    }

    /// `GET /api/spaces/detect`: the space matching a directory and/or git
    /// remote, or `None` (the API answers 200 with an empty body on no match).
    pub(crate) async fn detect_space(
        &self,
        local_path: Option<&str>,
        remote_url: Option<&str>,
    ) -> Result<Option<Value>> {
        let mut query = Vec::new();
        if let Some(path) = local_path {
            query.push(("localPath", path.to_string()));
        }
        if let Some(url) = remote_url {
            query.push(("remoteUrl", url.to_string()));
        }
        let response = self
            .http
            .get(format!("{}/api/spaces/detect", self.base))
            .query(&query)
            .send()
            .await
            .with_context(|| format!("could not reach fubbik at {}", self.base))?;
        if !response.status().is_success() {
            bail!("API {} for /api/spaces/detect", response.status());
        }
        let body = response.bytes().await?;
        if body.is_empty() {
            return Ok(None);
        }
        Ok(serde_json::from_slice(&body)?)
    }

    pub(crate) async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        let response = self
            .attribute(self.http.get(format!("{}{path}", self.base)))
            .query(query)
            .send()
            .await
            .with_context(|| format!("could not reach fubbik at {} (is the fubbik desktop app, or `fubbik serve`, running?)", self.base))?;
        decode(response, path).await
    }

    /// Enabled feature keys from `GET /api/capabilities`, or `None` when the
    /// server is unreachable, slow, or too old to have the endpoint.
    pub(crate) async fn capabilities(&self) -> Option<Vec<String>> {
        let response = self
            .http
            .get(format!("{}/api/capabilities", self.base))
            .timeout(std::time::Duration::from_secs(2))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body: Value = response.json().await.ok()?;
        let features = body.get("features")?.as_array()?;
        Some(
            features
                .iter()
                .filter_map(|feature| feature.as_str().map(str::to_string))
                .collect(),
        )
    }

    pub(crate) async fn send(&self, method: Method, path: &str, body: Value) -> Result<Value> {
        let response = self
            .attribute(self.http.request(method, format!("{}{path}", self.base)))
            .json(&body)
            .send()
            .await
            .with_context(|| format!("could not reach fubbik at {} (is the fubbik desktop app, or `fubbik serve`, running?)", self.base))?;
        decode(response, path).await
    }
}

async fn decode(response: reqwest::Response, path: &str) -> Result<Value> {
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        bail!("API {status} for {path}: {body}");
    }
    Ok(response.json().await?)
}
