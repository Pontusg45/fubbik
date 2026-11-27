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
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"claim":null,"task":null})))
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
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"sp1","name":"Fubbik"})))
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
