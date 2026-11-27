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
    // Then all sixty-one tools are unique and expose object schemas
    assert_eq!(count, 61);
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
    let (server, _mock) = server_with_features(Some(json!(["requirements", "coordination"]))).await;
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
