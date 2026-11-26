mod common;

use axum::http::{Method, StatusCode};
use common::{TestApp, TestUser};

async fn signup(app: TestApp, email: &str) -> TestUser {
    app.signup(email, "Agent").await
}

async fn send(
    app: TestApp,
    user: &TestUser,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> axum::response::Response {
    app.request(
        Some(user),
        method.parse::<Method>().expect("test method must be valid"),
        path,
        body,
    )
    .await
}

async fn json(response: axum::response::Response) -> serde_json::Value {
    TestApp::json(response).await
}

async fn create_plan(app: TestApp, user: &TestUser) -> (String, String) {
    let response = send(
        app.clone(),
        user,
        "POST",
        "/api/plans",
        Some(serde_json::json!({ "title": "Coordinate", "tasks": [{ "title": "Research" }] })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let plan_id = json(response).await["id"].as_str().unwrap().to_string();
    let detail = json(send(app, user, "GET", &format!("/api/plans/{plan_id}"), None).await).await;
    let task_id = detail["tasks"][0]["id"].as_str().unwrap().to_string();
    (plan_id, task_id)
}

async fn join_run(app: TestApp, user: &TestUser, plan_id: &str, handle: &str) -> serde_json::Value {
    let response = send(
        app,
        user,
        "POST",
        &format!("/api/plans/{plan_id}/board/runs"),
        Some(serde_json::json!({
            "handle": handle,
            "externalKey": format!("integration/{handle}")
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    json(response).await
}

async fn write_entry(
    app: TestApp,
    user: &TestUser,
    plan_id: &str,
    body: serde_json::Value,
) -> serde_json::Value {
    let response = send(
        app,
        user,
        "POST",
        &format!("/api/plans/{plan_id}/board/entries"),
        Some(body),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    json(response).await
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn agent_can_join_claim_complete_and_reconnect(pool: sqlx::PgPool) {
    // Given
    let app = TestApp::new(pool);
    let cookie = signup(app.clone(), "workflow@coord.test").await;
    let (plan_id, task_id) = create_plan(app.clone(), &cookie).await;
    let join_body = serde_json::json!({ "handle": "worker", "externalKey": "thread/worker" });
    let joined = json(
        send(
            app.clone(),
            &cookie,
            "POST",
            &format!("/api/plans/{plan_id}/board/runs"),
            Some(join_body.clone()),
        )
        .await,
    )
    .await;
    let run_id = joined["id"].as_str().unwrap();

    // When
    let claim = send(
        app.clone(),
        &cookie,
        "POST",
        &format!("/api/plans/{plan_id}/board/tasks/{task_id}/claim"),
        Some(serde_json::json!({ "runId": run_id, "action": "claim" })),
    )
    .await;
    // Then
    assert_eq!(claim.status(), StatusCode::OK);

    let transition = send(
        app.clone(),
        &cookie,
        "POST",
        &format!("/api/plans/{plan_id}/board/tasks/{task_id}/transition"),
        Some(serde_json::json!({
            "runId": run_id,
            "status": "done",
            "note": "Delivered",
            "clientMutationId": "complete-1"
        })),
    )
    .await;
    assert_eq!(transition.status(), StatusCode::OK);

    let board = json(
        send(
            app.clone(),
            &cookie,
            "GET",
            &format!("/api/plans/{plan_id}/board?runId={run_id}"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(board["tasks"][0]["status"], "done");
    assert_eq!(board["entries"][0]["body"], "Delivered");
    assert_eq!(board["claims"], serde_json::json!([]));

    let rejoined = json(
        send(
            app,
            &cookie,
            "POST",
            &format!("/api/plans/{plan_id}/board/runs"),
            Some(join_body),
        )
        .await,
    )
    .await;
    assert_eq!(rejoined["id"], joined["id"]);
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn board_is_user_scoped_and_claim_conflicts_are_409(pool: sqlx::PgPool) {
    // Given
    let app = TestApp::new(pool);
    let alice = signup(app.clone(), "alice@coord.test").await;
    let bob = signup(app.clone(), "bob@coord.test").await;
    let (plan_id, task_id) = create_plan(app.clone(), &alice).await;
    let a = json(
        send(
            app.clone(),
            &alice,
            "POST",
            &format!("/api/plans/{plan_id}/board/runs"),
            Some(serde_json::json!({ "handle": "a" })),
        )
        .await,
    )
    .await;
    let b = json(
        send(
            app.clone(),
            &alice,
            "POST",
            &format!("/api/plans/{plan_id}/board/runs"),
            Some(serde_json::json!({ "handle": "b" })),
        )
        .await,
    )
    .await;

    // When
    let first = send(
        app.clone(),
        &alice,
        "POST",
        &format!("/api/plans/{plan_id}/board/tasks/{task_id}/claim"),
        Some(serde_json::json!({ "runId": a["id"], "action": "claim" })),
    )
    .await;
    // Then
    assert_eq!(first.status(), StatusCode::OK);
    let second = send(
        app.clone(),
        &alice,
        "POST",
        &format!("/api/plans/{plan_id}/board/tasks/{task_id}/claim"),
        Some(serde_json::json!({ "runId": b["id"], "action": "claim" })),
    )
    .await;
    assert_eq!(second.status(), StatusCode::CONFLICT);

    let foreign = send(
        app,
        &bob,
        "GET",
        &format!("/api/plans/{plan_id}/board"),
        None,
    )
    .await;
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn direct_messages_pagination_and_acknowledgement_work_over_http(pool: sqlx::PgPool) {
    // Given
    let app = TestApp::new(pool);
    let cookie = signup(app.clone(), "messages@coord.test").await;
    let (plan_id, _) = create_plan(app.clone(), &cookie).await;
    let root = join_run(app.clone(), &cookie, &plan_id, "root").await;
    let child = join_run(app.clone(), &cookie, &plan_id, "child").await;
    let sibling = join_run(app.clone(), &cookie, &plan_id, "sibling").await;

    let public_one = write_entry(
        app.clone(),
        &cookie,
        &plan_id,
        serde_json::json!({
            "runId": child["id"],
            "kind": "progress",
            "body": "Public one",
            "clientMutationId": "messages-1"
        }),
    )
    .await;
    write_entry(
        app.clone(),
        &cookie,
        &plan_id,
        serde_json::json!({
            "runId": child["id"],
            "recipientRunId": root["id"],
            "kind": "question",
            "body": "Root only",
            "clientMutationId": "messages-2"
        }),
    )
    .await;
    let public_two = write_entry(
        app.clone(),
        &cookie,
        &plan_id,
        serde_json::json!({
            "runId": child["id"],
            "kind": "note",
            "body": "Public two",
            "clientMutationId": "messages-3"
        }),
    )
    .await;

    // When
    let root_board = json(
        send(
            app.clone(),
            &cookie,
            "GET",
            &format!(
                "/api/plans/{plan_id}/board?runId={}",
                root["id"].as_str().unwrap()
            ),
            None,
        )
        .await,
    )
    .await;
    // Then
    assert_eq!(root_board["entries"].as_array().unwrap().len(), 3);

    let first_page = json(
        send(
            app.clone(),
            &cookie,
            "GET",
            &format!(
                "/api/plans/{plan_id}/board?runId={}&limit=1",
                sibling["id"].as_str().unwrap()
            ),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(first_page["entries"][0]["id"], public_one["id"]);
    assert_eq!(first_page["cursor"]["hasMore"], true);
    let cursor = first_page["cursor"]["nextSequence"].as_i64().unwrap();

    let second_page = json(
        send(
            app.clone(),
            &cookie,
            "GET",
            &format!(
                "/api/plans/{plan_id}/board?runId={}&afterSequence={cursor}&limit=1",
                sibling["id"].as_str().unwrap()
            ),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(second_page["entries"][0]["id"], public_two["id"]);
    assert_eq!(second_page["cursor"]["hasMore"], false);
    let final_cursor = second_page["cursor"]["nextSequence"].as_i64().unwrap();

    let ack = send(
        app.clone(),
        &cookie,
        "POST",
        &format!(
            "/api/plans/{plan_id}/board/runs/{}/ack",
            sibling["id"].as_str().unwrap()
        ),
        Some(serde_json::json!({ "throughSequence": final_cursor })),
    )
    .await;
    assert_eq!(ack.status(), StatusCode::OK);
    assert_eq!(json(ack).await["lastAckSequence"], final_cursor);

    let impossible_ack = send(
        app,
        &cookie,
        "POST",
        &format!(
            "/api/plans/{plan_id}/board/runs/{}/ack",
            sibling["id"].as_str().unwrap()
        ),
        Some(serde_json::json!({ "throughSequence": final_cursor + 1 })),
    )
    .await;
    assert_eq!(impossible_ack.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn journal_writes_are_idempotent_and_reject_mutation_key_reuse(pool: sqlx::PgPool) {
    // Given
    let app = TestApp::new(pool);
    let cookie = signup(app.clone(), "idempotency@coord.test").await;
    let (plan_id, task_id) = create_plan(app.clone(), &cookie).await;
    let worker = join_run(app.clone(), &cookie, &plan_id, "worker").await;
    let body = serde_json::json!({
        "runId": worker["id"],
        "taskId": task_id,
        "kind": "artifact",
        "body": "Commit abc123",
        "metadata": { "commit": "abc123" },
        "clientMutationId": "artifact-1"
    });

    let first = write_entry(app.clone(), &cookie, &plan_id, body.clone()).await;
    // When
    let retry = write_entry(app.clone(), &cookie, &plan_id, body).await;
    // Then
    assert_eq!(retry["id"], first["id"]);
    assert_eq!(retry["sequence"], first["sequence"]);

    let reused = send(
        app.clone(),
        &cookie,
        "POST",
        &format!("/api/plans/{plan_id}/board/entries"),
        Some(serde_json::json!({
            "runId": worker["id"],
            "taskId": task_id,
            "kind": "artifact",
            "body": "A different commit",
            "clientMutationId": "artifact-1"
        })),
    )
    .await;
    assert_eq!(reused.status(), StatusCode::CONFLICT);

    let board = json(
        send(
            app,
            &cookie,
            "GET",
            &format!("/api/plans/{plan_id}/board"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(board["entries"].as_array().unwrap().len(), 1);
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn only_the_claim_holder_can_renew_release_or_transition_a_task(pool: sqlx::PgPool) {
    // Given
    let app = TestApp::new(pool);
    let cookie = signup(app.clone(), "leases@coord.test").await;
    let (plan_id, task_id) = create_plan(app.clone(), &cookie).await;
    let holder = join_run(app.clone(), &cookie, &plan_id, "holder").await;
    let other = join_run(app.clone(), &cookie, &plan_id, "other").await;
    let claim_path = format!("/api/plans/{plan_id}/board/tasks/{task_id}/claim");

    // When
    let invalid_lease = send(
        app.clone(),
        &cookie,
        "POST",
        &claim_path,
        Some(serde_json::json!({ "runId": holder["id"], "action": "claim", "leaseSeconds": 10 })),
    )
    .await;
    // Then
    assert_eq!(invalid_lease.status(), StatusCode::BAD_REQUEST);

    let claimed = send(
        app.clone(),
        &cookie,
        "POST",
        &claim_path,
        Some(serde_json::json!({ "runId": holder["id"], "action": "claim", "leaseSeconds": 60 })),
    )
    .await;
    assert_eq!(claimed.status(), StatusCode::OK);

    for action in ["renew", "release"] {
        let response = send(
            app.clone(),
            &cookie,
            "POST",
            &claim_path,
            Some(serde_json::json!({ "runId": other["id"], "action": action, "leaseSeconds": 60 })),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::CONFLICT,
            "other run unexpectedly performed {action}"
        );
    }

    let renewed = send(
        app.clone(),
        &cookie,
        "POST",
        &claim_path,
        Some(serde_json::json!({ "runId": holder["id"], "action": "renew", "leaseSeconds": 120 })),
    )
    .await;
    assert_eq!(renewed.status(), StatusCode::OK);
    assert_eq!(json(renewed).await["action"], "renew");

    let released = send(
        app.clone(),
        &cookie,
        "POST",
        &claim_path,
        Some(serde_json::json!({ "runId": holder["id"], "action": "release" })),
    )
    .await;
    assert_eq!(released.status(), StatusCode::OK);
    assert_eq!(json(released).await["claim"], serde_json::Value::Null);

    let transition_without_claim = send(
        app,
        &cookie,
        "POST",
        &format!("/api/plans/{plan_id}/board/tasks/{task_id}/transition"),
        Some(serde_json::json!({
            "runId": holder["id"],
            "status": "in_progress",
            "clientMutationId": "after-release"
        })),
    )
    .await;
    assert_eq!(transition_without_claim.status(), StatusCode::CONFLICT);
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn reconnect_identity_and_parent_links_are_plan_scoped(pool: sqlx::PgPool) {
    // Given
    let app = TestApp::new(pool);
    let cookie = signup(app.clone(), "identity@coord.test").await;
    let (first_plan, _) = create_plan(app.clone(), &cookie).await;
    let (second_plan, _) = create_plan(app.clone(), &cookie).await;
    let root = join_run(app.clone(), &cookie, &first_plan, "root").await;

    // When
    let child = send(
        app.clone(),
        &cookie,
        "POST",
        &format!("/api/plans/{first_plan}/board/runs"),
        Some(serde_json::json!({
            "handle": "child",
            "parentRunId": root["id"],
            "externalKey": "identity/child"
        })),
    )
    .await;
    // Then
    assert_eq!(child.status(), StatusCode::OK);
    assert_eq!(json(child).await["parentRunId"], root["id"]);

    let changed_identity = send(
        app.clone(),
        &cookie,
        "POST",
        &format!("/api/plans/{first_plan}/board/runs"),
        Some(serde_json::json!({
            "handle": "renamed-child",
            "parentRunId": root["id"],
            "externalKey": "identity/child"
        })),
    )
    .await;
    assert_eq!(changed_identity.status(), StatusCode::CONFLICT);

    let foreign_parent = send(
        app.clone(),
        &cookie,
        "POST",
        &format!("/api/plans/{second_plan}/board/runs"),
        Some(serde_json::json!({
            "handle": "misplaced-child",
            "parentRunId": root["id"]
        })),
    )
    .await;
    assert_eq!(foreign_parent.status(), StatusCode::NOT_FOUND);

    let unknown_reader = send(
        app,
        &cookie,
        "GET",
        &format!("/api/plans/{first_plan}/board?runId=missing-run"),
        None,
    )
    .await;
    assert_eq!(unknown_reader.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn completing_a_claimed_prerequisite_unblocks_dependents_and_retries_safely(
    pool: sqlx::PgPool,
) {
    // Given
    let app = TestApp::new(pool);
    let cookie = signup(app.clone(), "dependencies@coord.test").await;
    let (plan_id, prerequisite_id) = create_plan(app.clone(), &cookie).await;
    // When
    let dependent_response = send(
        app.clone(),
        &cookie,
        "POST",
        &format!("/api/plans/{plan_id}/tasks"),
        Some(serde_json::json!({ "title": "Implement" })),
    )
    .await;
    // Then
    assert_eq!(dependent_response.status(), StatusCode::OK);
    let dependent = json(dependent_response).await;
    let dependent_id = dependent["id"].as_str().unwrap();

    let dependency = send(
        app.clone(),
        &cookie,
        "POST",
        &format!("/api/plans/{plan_id}/tasks/{dependent_id}/dependencies"),
        Some(serde_json::json!({ "dependsOnTaskId": prerequisite_id })),
    )
    .await;
    assert_eq!(dependency.status(), StatusCode::OK);
    let blocked = send(
        app.clone(),
        &cookie,
        "PATCH",
        &format!("/api/plans/{plan_id}/tasks/{dependent_id}"),
        Some(serde_json::json!({ "status": "blocked" })),
    )
    .await;
    assert_eq!(blocked.status(), StatusCode::OK);

    let worker = join_run(app.clone(), &cookie, &plan_id, "dependency-worker").await;
    let claim = send(
        app.clone(),
        &cookie,
        "POST",
        &format!("/api/plans/{plan_id}/board/tasks/{prerequisite_id}/claim"),
        Some(serde_json::json!({ "runId": worker["id"], "action": "claim" })),
    )
    .await;
    assert_eq!(claim.status(), StatusCode::OK);

    let transition_body = serde_json::json!({
        "runId": worker["id"],
        "status": "done",
        "note": "Prerequisite complete",
        "clientMutationId": "dependency-complete-1"
    });
    let transition_path = format!("/api/plans/{plan_id}/board/tasks/{prerequisite_id}/transition");
    let first_response = send(
        app.clone(),
        &cookie,
        "POST",
        &transition_path,
        Some(transition_body.clone()),
    )
    .await;
    assert_eq!(first_response.status(), StatusCode::OK);
    let first = json(first_response).await;

    let retry_response = send(
        app.clone(),
        &cookie,
        "POST",
        &transition_path,
        Some(transition_body),
    )
    .await;
    assert_eq!(retry_response.status(), StatusCode::OK);
    let retry = json(retry_response).await;
    assert_eq!(retry["entry"]["id"], first["entry"]["id"]);

    let board = json(
        send(
            app,
            &cookie,
            "GET",
            &format!("/api/plans/{plan_id}/board"),
            None,
        )
        .await,
    )
    .await;
    let tasks = board["tasks"].as_array().unwrap();
    let prerequisite = tasks
        .iter()
        .find(|task| task["id"] == prerequisite_id)
        .unwrap();
    let dependent = tasks
        .iter()
        .find(|task| task["id"] == dependent_id)
        .unwrap();
    assert_eq!(prerequisite["status"], "done");
    assert_eq!(dependent["status"], "pending");
    assert_eq!(dependent["dependsOn"], serde_json::json!([prerequisite_id]));
    assert_eq!(board["claims"], serde_json::json!([]));
    assert_eq!(board["entries"].as_array().unwrap().len(), 1);
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn every_coordination_endpoint_requires_a_session(pool: sqlx::PgPool) {
    // Given
    let app = TestApp::new(pool);
    let requests = [
        ("GET", "/api/plans/plan/board", None),
        ("GET", "/api/board/stats", None),
        (
            "POST",
            "/api/plans/plan/board/runs",
            Some(serde_json::json!({ "handle": "worker" })),
        ),
        (
            "POST",
            "/api/plans/plan/board/tasks/task/claim",
            Some(serde_json::json!({ "runId": "run", "action": "claim" })),
        ),
        (
            "POST",
            "/api/plans/plan/board/tasks/task/transition",
            Some(serde_json::json!({
                "runId": "run",
                "status": "done",
                "clientMutationId": "transition"
            })),
        ),
        (
            "POST",
            "/api/plans/plan/board/tasks/task/assign",
            Some(serde_json::json!({
                "runId": "run",
                "agentProfile": "sonnet",
                "clientMutationId": "assign"
            })),
        ),
        (
            "POST",
            "/api/plans/plan/board/tasks/task/review",
            Some(serde_json::json!({
                "runId": "run",
                "verdict": "approve",
                "clientMutationId": "review"
            })),
        ),
        (
            "POST",
            "/api/plans/plan/board/entries",
            Some(serde_json::json!({
                "runId": "run",
                "kind": "note",
                "body": "hello",
                "clientMutationId": "entry"
            })),
        ),
        (
            "POST",
            "/api/plans/plan/board/runs/run/ack",
            Some(serde_json::json!({ "throughSequence": 0 })),
        ),
    ];

    for (method, path, body) in requests {
        // When
        let response = app
            .request(
                None,
                method.parse::<Method>().expect("test method must be valid"),
                path,
                body,
            )
            .await;
        // Then
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "{method} {path} was not protected"
        );
    }
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn claim_next_and_active_runs_work_over_http(pool: sqlx::PgPool) {
    // Given a plan with one task and a joined run
    let app = TestApp::new(pool);
    let user = signup(app.clone(), "claim-next@example.test").await;
    let (plan_id, task_id) = create_plan(app.clone(), &user).await;
    let run = join_run(app.clone(), &user, &plan_id, "worker").await;
    let run_id = run["id"].as_str().unwrap();
    let path = format!("/api/plans/{plan_id}/board/claim-next");

    // When the run claims the next task
    let first = send(
        app.clone(),
        &user,
        "POST",
        &path,
        Some(serde_json::json!({ "runId": run_id })),
    )
    .await;
    // Then it gets the task and a claim
    assert_eq!(first.status(), StatusCode::OK);
    let first = json(first).await;
    assert_eq!(first["task"]["id"], task_id);
    assert_eq!(first["claim"]["agentRunId"], run_id);

    // And a second call finds nothing ready
    let second = json(
        send(
            app.clone(),
            &user,
            "POST",
            &path,
            Some(serde_json::json!({ "runId": run_id })),
        )
        .await,
    )
    .await;
    assert!(second["claim"].is_null() && second["task"].is_null());

    // And the run shows up as active with its claim
    let active = send(app.clone(), &user, "GET", "/api/board/active", None).await;
    assert_eq!(active.status(), StatusCode::OK);
    let active = json(active).await;
    assert_eq!(active["runs"][0]["runId"], run_id);
    assert_eq!(active["runs"][0]["planTitle"], "Coordinate");
    assert_eq!(active["runs"][0]["claims"][0]["taskId"], task_id);

    // And a short long-poll returns the board
    let waited = send(
        app,
        &user,
        "GET",
        &format!("/api/plans/{plan_id}/board?afterSequence=999&waitSeconds=1"),
        None,
    )
    .await;
    assert_eq!(waited.status(), StatusCode::OK);
}

async fn make_space(app: TestApp, user: &TestUser, name: &str) -> String {
    let response = send(
        app,
        user,
        "POST",
        "/api/spaces",
        Some(serde_json::json!({ "name": name })),
    )
    .await;
    assert!(response.status().is_success());
    json(response).await["id"].as_str().unwrap().to_string()
}

async fn make_workspace(app: TestApp, user: &TestUser, name: &str, spaces: &[&str]) -> String {
    let response = send(
        app.clone(),
        user,
        "POST",
        "/api/workspaces",
        Some(serde_json::json!({ "name": name })),
    )
    .await;
    assert!(response.status().is_success());
    let id = json(response).await["id"].as_str().unwrap().to_string();
    for space in spaces {
        let added = send(
            app.clone(),
            user,
            "POST",
            &format!("/api/workspaces/{id}/spaces"),
            Some(serde_json::json!({ "spaceId": space })),
        )
        .await;
        assert!(added.status().is_success());
    }
    id
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn multi_project_plan_filters_claims_by_space_and_checks_ownership(pool: sqlx::PgPool) {
    // Given a workspace of two spaces and a plan with one task per space
    let app = TestApp::new(pool);
    let user = signup(app.clone(), "multi@coord.test").await;
    let front = make_space(app.clone(), &user, "front").await;
    let back = make_space(app.clone(), &user, "back").await;
    let ws = make_workspace(app.clone(), &user, "product", &[&front, &back]).await;
    let created = send(
        app.clone(),
        &user,
        "POST",
        "/api/plans",
        Some(serde_json::json!({
            "title": "Cross-repo",
            "workspaceId": ws,
            "tasks": [
                { "title": "backend work", "spaceId": back },
                { "title": "frontend work", "spaceId": front }
            ]
        })),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let plan = json(created).await;
    let plan_id = plan["id"].as_str().unwrap();
    assert_eq!(plan["workspaceId"], ws);

    // Then the detail and board expose the fields
    let detail = json(
        send(
            app.clone(),
            &user,
            "GET",
            &format!("/api/plans/{plan_id}"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(detail["plan"]["workspaceId"], ws);
    assert_eq!(detail["tasks"][0]["spaceId"], back);
    let worker = join_run(app.clone(), &user, plan_id, "front-worker").await;
    let board = json(
        send(
            app.clone(),
            &user,
            "GET",
            &format!("/api/plans/{plan_id}/board"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(board["tasks"][1]["spaceId"], front);

    // And claim-next with spaceId skips the other project's (earlier) task
    let claimed = json(
        send(
            app.clone(),
            &user,
            "POST",
            &format!("/api/plans/{plan_id}/board/claim-next"),
            Some(serde_json::json!({ "runId": worker["id"], "spaceId": front })),
        )
        .await,
    )
    .await;
    assert_eq!(claimed["task"]["title"], "frontend work");
    let none = json(
        send(
            app.clone(),
            &user,
            "POST",
            &format!("/api/plans/{plan_id}/board/claim-next"),
            Some(serde_json::json!({ "runId": worker["id"], "spaceId": front })),
        )
        .await,
    )
    .await;
    assert!(none["task"].is_null());

    // And a plan list by space matches through the workspace
    let listed = json(
        send(
            app.clone(),
            &user,
            "GET",
            &format!("/api/plans?spaceId={front}"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let by_ws = json(
        send(
            app.clone(),
            &user,
            "GET",
            &format!("/api/plans?workspaceId={ws}"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(by_ws.as_array().unwrap().len(), 1);

    // And another user's workspace or space is refused
    let other = signup(app.clone(), "other@coord.test").await;
    let theirs = make_space(app.clone(), &other, "theirs").await;
    let their_ws = make_workspace(app.clone(), &other, "theirs-ws", &[]).await;
    let bad_ws = send(
        app.clone(),
        &user,
        "PATCH",
        &format!("/api/plans/{plan_id}"),
        Some(serde_json::json!({ "workspaceId": their_ws })),
    )
    .await;
    assert_eq!(bad_ws.status(), StatusCode::NOT_FOUND);
    let task_id = detail["tasks"][0]["id"].as_str().unwrap();
    let bad_space = send(
        app.clone(),
        &user,
        "PATCH",
        &format!("/api/plans/{plan_id}/tasks/{task_id}"),
        Some(serde_json::json!({ "spaceId": theirs })),
    )
    .await;
    assert_eq!(bad_space.status(), StatusCode::NOT_FOUND);
    // And an explicit null clears the task space
    let cleared = json(
        send(
            app,
            &user,
            "PATCH",
            &format!("/api/plans/{plan_id}/tasks/{task_id}"),
            Some(serde_json::json!({ "spaceId": null })),
        )
        .await,
    )
    .await;
    assert!(cleared["spaceId"].is_null());
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn assign_endpoint_validates_profile_and_assignee(pool: sqlx::PgPool) {
    // Given a plan with a task, an orchestrator run, a worker run and a configured profile
    let app = TestApp::with_agent_profiles(
        pool.clone(),
        "[agents.sonnet]\ncommand = \"x {prompt_file}\"\n",
    );
    let user = signup(app.clone(), "assign@coord.test").await;
    let (plan_id, task_id) = create_plan(app.clone(), &user).await;
    let boss = join_run(app.clone(), &user, &plan_id, "boss").await;
    let worker = join_run(app.clone(), &user, &plan_id, "worker").await;
    let (other_plan, _) = create_plan(app.clone(), &user).await;
    let foreign = join_run(app.clone(), &user, &other_plan, "foreign").await;
    let path = format!("/api/plans/{plan_id}/board/tasks/{task_id}/assign");
    let boss_id = boss["id"].as_str().unwrap();
    let worker_id = worker["id"].as_str().unwrap();

    // When an unknown profile is assigned
    let unknown = send(
        app.clone(),
        &user,
        "POST",
        &path,
        Some(
            serde_json::json!({"runId": boss_id, "agentProfile": "gpt", "clientMutationId": "m1"}),
        ),
    )
    .await;
    // Then it is a 400
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
    assert!(
        json(unknown)
            .await
            .to_string()
            .contains("unknown agent profile: gpt")
    );

    // When the assignee is a run of another plan
    let foreign_run = send(
        app.clone(),
        &user,
        "POST",
        &path,
        Some(serde_json::json!({"runId": boss_id, "assigneeRunId": foreign["id"], "clientMutationId": "m2"})),
    )
    .await;
    // Then it is a 404
    assert_eq!(foreign_run.status(), StatusCode::NOT_FOUND);

    // When a valid assignment is made
    let ok = send(
        app.clone(),
        &user,
        "POST",
        &path,
        Some(serde_json::json!({"runId": boss_id, "agentProfile": "sonnet", "assigneeRunId": worker_id, "clientMutationId": "m3"})),
    )
    .await;
    // Then the task carries it and a decision entry is returned
    assert_eq!(ok.status(), StatusCode::OK);
    let body = json(ok).await;
    assert_eq!(body["task"]["agentProfile"], "sonnet");
    assert_eq!(body["task"]["assignedRunId"], worker_id);
    assert_eq!(body["entry"]["kind"], "decision");

    // When the profile is cleared with null
    let cleared = send(
        app,
        &user,
        "POST",
        &path,
        Some(serde_json::json!({"runId": boss_id, "agentProfile": null, "clientMutationId": "m4"})),
    )
    .await;
    // Then only the profile is cleared
    let body = json(cleared).await;
    assert!(body["task"]["agentProfile"].is_null());
    assert_eq!(body["task"]["assignedRunId"], worker_id);
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn review_gate_flow_works_over_http(pool: sqlx::PgPool) {
    // Given a plan with the review gate on (metadata passes through plan create)
    let app = TestApp::new(pool);
    let user = signup(app.clone(), "gated@coord.test").await;
    let created = send(
        app.clone(),
        &user,
        "POST",
        "/api/plans",
        Some(serde_json::json!({
            "title": "Gated", "tasks": [{ "title": "Work" }], "metadata": { "reviewGate": true }
        })),
    )
    .await;
    let plan_id = json(created).await["id"].as_str().unwrap().to_string();
    let detail = json(
        send(
            app.clone(),
            &user,
            "GET",
            &format!("/api/plans/{plan_id}"),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(detail["plan"]["metadata"]["reviewGate"], true);
    let task_id = detail["tasks"][0]["id"].as_str().unwrap().to_string();
    let worker = join_run(app.clone(), &user, &plan_id, "worker").await;
    let boss = send(
        app.clone(),
        &user,
        "POST",
        &format!("/api/plans/{plan_id}/board/runs"),
        Some(serde_json::json!({"handle": "boss", "externalKey": "integration/boss", "capabilities": ["orchestrate"]})),
    )
    .await;
    let boss = json(boss).await;
    let base = format!("/api/plans/{plan_id}/board/tasks/{task_id}");
    send(
        app.clone(),
        &user,
        "POST",
        &format!("{base}/claim"),
        Some(serde_json::json!({"runId": worker["id"], "action": "claim", "leaseSeconds": 600})),
    )
    .await;
    // When the worker tries done, then review
    let done = send(
        app.clone(),
        &user,
        "POST",
        &format!("{base}/transition"),
        Some(
            serde_json::json!({"runId": worker["id"], "status": "done", "clientMutationId": "t1"}),
        ),
    )
    .await;
    assert_eq!(done.status(), StatusCode::BAD_REQUEST);
    let review = send(
        app.clone(),
        &user,
        "POST",
        &format!("{base}/transition"),
        Some(serde_json::json!({"runId": worker["id"], "status": "review", "clientMutationId": "t2"})),
    )
    .await;
    assert_eq!(review.status(), StatusCode::OK);
    // And a plain run may not review, but the orchestrator may
    let denied = send(
        app.clone(),
        &user,
        "POST",
        &format!("{base}/review"),
        Some(serde_json::json!({"runId": worker["id"], "verdict": "approve", "clientMutationId": "r0"})),
    )
    .await;
    assert_eq!(denied.status(), StatusCode::CONFLICT);
    let approved = send(
        app,
        &user,
        "POST",
        &format!("{base}/review"),
        Some(serde_json::json!({"runId": boss["id"], "verdict": "approve", "clientMutationId": "r1"})),
    )
    .await;
    // Then the task is done with a decision entry
    assert_eq!(approved.status(), StatusCode::OK);
    let body = json(approved).await;
    assert_eq!(body["task"]["status"], "done");
    assert_eq!(body["entry"]["metadata"]["verdict"], "approved");
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn flagged_questions_list_as_escalations_until_answered(pool: sqlx::PgPool) {
    let app = TestApp::new(pool);
    let user = signup(app.clone(), "escalate@example.test").await;
    let (plan_id, _) = create_plan(app.clone(), &user).await;
    let worker = join_run(app.clone(), &user, &plan_id, "worker").await;
    let human = join_run(app.clone(), &user, &plan_id, "human").await;
    let question = write_entry(
        app.clone(),
        &user,
        &plan_id,
        serde_json::json!({
            "runId": worker["id"], "kind": "question", "body": "Which db?",
            "metadata": {"escalate": true}, "clientMutationId": "q-1"
        }),
    )
    .await;
    let list = send(app.clone(), &user, "GET", "/api/board/escalations", None).await;
    assert_eq!(list.status(), StatusCode::OK);
    let list = json(list).await;
    assert_eq!(list[0]["entry"]["id"], question["id"]);
    assert_eq!(list[0]["planTitle"], "Coordinate");
    write_entry(
        app.clone(),
        &user,
        &plan_id,
        serde_json::json!({
            "runId": human["id"], "kind": "answer", "body": "pg",
            "replyToId": question["id"], "clientMutationId": "a-1"
        }),
    )
    .await;
    let list = json(send(app, &user, "GET", "/api/board/escalations", None).await).await;
    assert!(list.as_array().unwrap().is_empty());
}

#[sqlx::test(migrations = "../fubbik-db/migrations")]
async fn ack_outcome_feeds_profile_stats(pool: sqlx::PgPool) {
    let app = TestApp::new(pool);
    let user = signup(app.clone(), "stats@example.test").await;
    let (plan_id, _) = create_plan(app.clone(), &user).await;
    let worker = send(
        app.clone(),
        &user,
        "POST",
        &format!("/api/plans/{plan_id}/board/runs"),
        Some(serde_json::json!({"handle": "w", "capabilities": ["sonnet"]})),
    )
    .await;
    let worker = json(worker).await;
    let ack = send(
        app.clone(),
        &user,
        "POST",
        &format!(
            "/api/plans/{plan_id}/board/runs/{}/ack",
            worker["id"].as_str().unwrap()
        ),
        Some(serde_json::json!({
            "throughSequence": 0, "status": "finished",
            "outcome": {"profile": "sonnet", "tokensIn": 10, "tokensOut": 20, "durationSec": 5}
        })),
    )
    .await;
    assert_eq!(ack.status(), StatusCode::OK);
    assert_eq!(json(ack).await["metadata"]["outcome"]["tokensOut"], 20);
    let stats = send(
        app.clone(),
        &user,
        "GET",
        "/api/board/stats?groupBy=profile",
        None,
    )
    .await;
    assert_eq!(stats.status(), StatusCode::OK);
    let stats = json(stats).await;
    assert_eq!(stats[0]["profile"], "sonnet");
    assert_eq!(stats[0]["finished"], 1);
    assert_eq!(stats[0]["avgTokens"], 30.0);
    let bad = send(app, &user, "GET", "/api/board/stats?groupBy=nope", None).await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
}
