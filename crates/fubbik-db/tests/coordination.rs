use fubbik_db::repo::{coordination, plan, user};

async fn board(pool: &sqlx::PgPool, suffix: &str) -> (String, String, String) {
    let user_id = user::create(pool, &format!("{suffix}@coord.test"), "Agent User", None)
        .await
        .unwrap()
        .id;
    let plan = plan::create(pool, &user_id, "Coordinate work", None, None)
        .await
        .unwrap();
    let task = plan::create_task(
        pool,
        &user_id,
        &plan.id,
        "Research",
        None,
        serde_json::json!([]),
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    (user_id, plan.id, task.id)
}

async fn run(
    pool: &sqlx::PgPool,
    user_id: &str,
    plan_id: &str,
    handle: &str,
) -> coordination::AgentRun {
    coordination::join_run(
        pool,
        user_id,
        plan_id,
        coordination::JoinRun {
            handle: handle.into(),
            parent_run_id: None,
            external_key: Some(format!("test/{handle}")),
            capabilities: vec![],
            metadata: serde_json::json!({}),
        },
    )
    .await
    .unwrap()
}

#[sqlx::test]
async fn run_reconnect_and_journal_sync_are_durable(pool: sqlx::PgPool) {
    // Given
    let (user_id, plan_id, task_id) = board(&pool, "reconnect").await;
    let root = coordination::join_run(
        &pool,
        &user_id,
        &plan_id,
        coordination::JoinRun {
            handle: "root".into(),
            parent_run_id: None,
            external_key: Some("thread/root".into()),
            capabilities: vec!["delegate".into()],
            metadata: serde_json::json!({}),
        },
    )
    .await
    .unwrap();
    // When
    let reconnected = coordination::join_run(
        &pool,
        &user_id,
        &plan_id,
        coordination::JoinRun {
            handle: "root".into(),
            parent_run_id: None,
            external_key: Some("thread/root".into()),
            capabilities: vec!["delegate".into()],
            metadata: serde_json::json!({}),
        },
    )
    .await
    .unwrap();
    // Then
    assert_eq!(root.id, reconnected.id);

    let entry = coordination::append_entry(
        &pool,
        &user_id,
        &plan_id,
        coordination::NewEntry {
            author_run_id: root.id.clone(),
            recipient_run_id: None,
            task_id: Some(task_id),
            reply_to_id: None,
            kind: "note".into(),
            body: "Persistent context".into(),
            metadata: serde_json::json!({}),
            client_mutation_id: "note-1".into(),
        },
    )
    .await
    .unwrap();

    let entries =
        coordination::list_entries_after(&pool, &user_id, &plan_id, Some(&root.id), 0, 100)
            .await
            .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, entry.id);
    assert_eq!(entries[0].body, "Persistent context");
}

#[sqlx::test]
async fn direct_entries_are_private_to_author_and_recipient(pool: sqlx::PgPool) {
    // Given
    let (user_id, plan_id, _) = board(&pool, "private").await;
    let root = run(&pool, &user_id, &plan_id, "root").await;
    let child = run(&pool, &user_id, &plan_id, "child").await;
    let sibling = run(&pool, &user_id, &plan_id, "sibling").await;
    // When
    coordination::append_entry(
        &pool,
        &user_id,
        &plan_id,
        coordination::NewEntry {
            task_id: None,
            author_run_id: child.id.clone(),
            recipient_run_id: Some(root.id.clone()),
            reply_to_id: None,
            kind: "question".into(),
            body: "secret".into(),
            metadata: serde_json::json!({}),
            client_mutation_id: "secret-1".into(),
        },
    )
    .await
    .unwrap();

    // Then
    assert_eq!(
        coordination::list_entries_after(&pool, &user_id, &plan_id, Some(&root.id), 0, 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        coordination::list_entries_after(&pool, &user_id, &plan_id, Some(&child.id), 0, 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        coordination::list_entries_after(&pool, &user_id, &plan_id, Some(&sibling.id), 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        coordination::list_entries_after(&pool, &user_id, &plan_id, None, 0, 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[sqlx::test]
async fn concurrent_entry_retry_creates_one_row(pool: sqlx::PgPool) {
    // Given
    let (user_id, plan_id, _) = board(&pool, "entry-retry").await;
    let root = run(&pool, &user_id, &plan_id, "root").await;
    let input = || coordination::NewEntry {
        task_id: None,
        author_run_id: root.id.clone(),
        recipient_run_id: None,
        reply_to_id: None,
        kind: "note".into(),
        body: "retry me".into(),
        metadata: serde_json::json!({}),
        client_mutation_id: "same-mutation".into(),
    };
    let (a, b) = tokio::join!(
        coordination::append_entry(&pool, &user_id, &plan_id, input()),
        coordination::append_entry(&pool, &user_id, &plan_id, input())
    );
    let a = a.unwrap();
    // When
    let b = b.unwrap();
    // Then
    assert_eq!(a.id, b.id);
    assert_eq!(
        coordination::list_entries_after(&pool, &user_id, &plan_id, None, 0, 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[sqlx::test]
async fn one_agent_wins_a_concurrent_claim_and_expiry_allows_takeover(pool: sqlx::PgPool) {
    // Given
    let (user_id, plan_id, task_id) = board(&pool, "claim").await;
    let a = run(&pool, &user_id, &plan_id, "a").await;
    let b = run(&pool, &user_id, &plan_id, "b").await;
    let pa = pool.clone();
    let pb = pool.clone();
    let ua = user_id.clone();
    let ub = user_id.clone();
    let pla = plan_id.clone();
    let plb = plan_id.clone();
    let ta = task_id.clone();
    let tb = task_id.clone();
    let ra = a.id.clone();
    let rb = b.id.clone();
    // When
    let (left, right) = tokio::join!(
        coordination::claim_task(&pa, &ua, &pla, &ta, &ra, 600),
        coordination::claim_task(&pb, &ub, &plb, &tb, &rb, 600)
    );
    // Then
    assert_ne!(
        left.is_ok(),
        right.is_ok(),
        "exactly one concurrent claim must win"
    );

    sqlx::query("UPDATE plan_task_claim SET lease_expires_at = now() - interval '1 second' WHERE task_id=$1")
        .bind(&task_id)
        .execute(&pool)
        .await
        .unwrap();
    let previous = left
        .ok()
        .map(|c| c.agent_run_id)
        .or_else(|| right.ok().map(|c| c.agent_run_id))
        .unwrap();
    let takeover = if previous == a.id { &b.id } else { &a.id };
    let claim = coordination::claim_task(&pool, &user_id, &plan_id, &task_id, takeover, 600)
        .await
        .unwrap();
    assert_eq!(&claim.agent_run_id, takeover);
}

#[sqlx::test]
async fn renew_never_acquires_an_absent_or_expired_claim(pool: sqlx::PgPool) {
    // Given
    let (user_id, plan_id, task_id) = board(&pool, "renew").await;
    // When
    let worker = run(&pool, &user_id, &plan_id, "worker").await;
    // Then
    assert!(
        coordination::renew_task(&pool, &user_id, &plan_id, &task_id, &worker.id, 600)
            .await
            .is_err()
    );
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &worker.id, 600)
        .await
        .unwrap();
    coordination::renew_task(&pool, &user_id, &plan_id, &task_id, &worker.id, 600)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE plan_task_claim SET lease_expires_at=now()-interval '1 second' WHERE task_id=$1",
    )
    .bind(&task_id)
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        coordination::renew_task(&pool, &user_id, &plan_id, &task_id, &worker.id, 600)
            .await
            .is_err()
    );
}

#[sqlx::test]
async fn terminal_transition_is_atomic_releases_claim_and_is_retry_safe(pool: sqlx::PgPool) {
    // Given
    let (user_id, plan_id, task_id) = board(&pool, "transition").await;
    let child = run(&pool, &user_id, &plan_id, "worker").await;
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &child.id, 600)
        .await
        .unwrap();

    // When
    let first = coordination::transition_claimed_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &child.id,
        "done",
        Some("Finished"),
        "transition-1",
    )
    .await
    .unwrap();
    // Then
    assert_eq!(first.0.status, "done");
    assert!(
        coordination::list_claims(&pool, &user_id, &plan_id)
            .await
            .unwrap()
            .is_empty()
    );

    let replay = coordination::transition_claimed_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &child.id,
        "done",
        Some("Finished"),
        "transition-1",
    )
    .await
    .unwrap();
    assert_eq!(first.1.id, replay.1.id);
    assert_eq!(
        coordination::list_entries_after(&pool, &user_id, &plan_id, None, 0, 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[sqlx::test]
async fn concurrent_transition_retry_returns_the_same_result(pool: sqlx::PgPool) {
    // Given
    let (user_id, plan_id, task_id) = board(&pool, "transition-race").await;
    let child = run(&pool, &user_id, &plan_id, "worker").await;
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &child.id, 600)
        .await
        .unwrap();

    let transition = || {
        coordination::transition_claimed_task(
            &pool,
            &user_id,
            &plan_id,
            &task_id,
            &child.id,
            "done",
            Some("Finished concurrently"),
            "transition-race-1",
        )
    };
    let (first, retry) = tokio::join!(transition(), transition());
    let first = first.unwrap();
    // When
    let retry = retry.unwrap();

    // Then
    assert_eq!(first.1.id, retry.1.id);
    assert_eq!(first.0.status, "done");
    assert_eq!(retry.0.status, "done");
    assert_eq!(
        coordination::list_entries_after(&pool, &user_id, &plan_id, None, 0, 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[sqlx::test]
async fn acknowledgements_only_move_forward(pool: sqlx::PgPool) {
    // Given
    let (user_id, plan_id, _) = board(&pool, "ack").await;
    let root = run(&pool, &user_id, &plan_id, "root").await;
    let entry = coordination::append_entry(
        &pool,
        &user_id,
        &plan_id,
        coordination::NewEntry {
            task_id: None,
            author_run_id: root.id.clone(),
            recipient_run_id: None,
            reply_to_id: None,
            kind: "note".into(),
            body: "one".into(),
            metadata: serde_json::json!({}),
            client_mutation_id: "ack-note".into(),
        },
    )
    .await
    .unwrap();
    let advanced = coordination::ack_run(
        &pool,
        &user_id,
        &plan_id,
        &root.id,
        entry.sequence,
        None,
        None,
    )
    .await
    .unwrap();
    // When
    let regressed = coordination::ack_run(&pool, &user_id, &plan_id, &root.id, 0, None, None)
        .await
        .unwrap();
    // Then
    assert_eq!(advanced.last_ack_sequence, entry.sequence);
    assert_eq!(regressed.last_ack_sequence, entry.sequence);
}

#[sqlx::test]
async fn deleting_a_plan_cascades_a_threaded_board(pool: sqlx::PgPool) {
    // Given
    let (user_id, plan_id, task_id) = board(&pool, "cascade").await;
    let root = run(&pool, &user_id, &plan_id, "root").await;
    let child = coordination::join_run(
        &pool,
        &user_id,
        &plan_id,
        coordination::JoinRun {
            handle: "child".into(),
            parent_run_id: Some(root.id.clone()),
            external_key: Some("cascade/child".into()),
            capabilities: vec![],
            metadata: serde_json::json!({}),
        },
    )
    .await
    .unwrap();
    let first = coordination::append_entry(
        &pool,
        &user_id,
        &plan_id,
        coordination::NewEntry {
            task_id: Some(task_id),
            author_run_id: child.id.clone(),
            recipient_run_id: Some(root.id),
            reply_to_id: None,
            kind: "question".into(),
            body: "Question".into(),
            metadata: serde_json::json!({}),
            client_mutation_id: "thread-1".into(),
        },
    )
    .await
    .unwrap();
    // When
    coordination::append_entry(
        &pool,
        &user_id,
        &plan_id,
        coordination::NewEntry {
            task_id: None,
            author_run_id: child.id,
            recipient_run_id: None,
            reply_to_id: Some(first.id),
            kind: "answer".into(),
            body: "Answer".into(),
            metadata: serde_json::json!({}),
            client_mutation_id: "thread-2".into(),
        },
    )
    .await
    .unwrap();

    // Then
    assert!(plan::delete(&pool, &user_id, &plan_id).await.unwrap());
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_run WHERE plan_id=$1")
        .bind(&plan_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

async fn task(pool: &sqlx::PgPool, user_id: &str, plan_id: &str, title: &str) -> String {
    plan::create_task(
        pool,
        user_id,
        plan_id,
        title,
        None,
        serde_json::json!([]),
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap()
    .id
}

async fn set_status(pool: &sqlx::PgPool, task_id: &str, status: &str) {
    sqlx::query("UPDATE plan_task SET status = $2 WHERE id = $1")
        .bind(task_id)
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
}

fn conflict_message(err: fubbik_core::error::AppError) -> String {
    match err {
        fubbik_core::error::AppError::Conflict(message) => message,
        other => panic!("expected conflict, got {other:?}"),
    }
}

#[sqlx::test]
async fn claim_refuses_finished_tasks_with_a_clear_conflict(pool: sqlx::PgPool) {
    // Given a done task and a skipped task
    let (user_id, plan_id, done_id) = board(&pool, "claim-done").await;
    let skipped_id = task(&pool, &user_id, &plan_id, "Skipped").await;
    set_status(&pool, &done_id, "done").await;
    set_status(&pool, &skipped_id, "skipped").await;
    let agent = run(&pool, &user_id, &plan_id, "a").await;
    // When
    let done = coordination::claim_task(&pool, &user_id, &plan_id, &done_id, &agent.id, 600)
        .await
        .unwrap_err();
    let skipped = coordination::claim_task(&pool, &user_id, &plan_id, &skipped_id, &agent.id, 600)
        .await
        .unwrap_err();
    // Then
    assert_eq!(conflict_message(done), "task is done");
    assert_eq!(conflict_message(skipped), "task is skipped");
}

#[sqlx::test]
async fn claim_refuses_tasks_with_unfinished_dependencies(pool: sqlx::PgPool) {
    // Given task B depends on task A
    let (user_id, plan_id, a) = board(&pool, "claim-deps").await;
    let b = task(&pool, &user_id, &plan_id, "B").await;
    plan::add_task_dependency(&pool, &user_id, &plan_id, &b, &a)
        .await
        .unwrap()
        .unwrap();
    let agent = run(&pool, &user_id, &plan_id, "a").await;
    // When B is claimed before A is done
    let err = coordination::claim_task(&pool, &user_id, &plan_id, &b, &agent.id, 600)
        .await
        .unwrap_err();
    // Then the message names the blocker
    assert!(conflict_message(err).contains(&a));
    // And once A is done, B is claimable
    set_status(&pool, &a, "done").await;
    let claim = coordination::claim_task(&pool, &user_id, &plan_id, &b, &agent.id, 600)
        .await
        .unwrap();
    assert_eq!(claim.task_id, b);
}

#[sqlx::test]
async fn claim_next_returns_ready_tasks_in_order_and_none_when_exhausted(pool: sqlx::PgPool) {
    // Given A (order first), B depends on A, C blocked, D free
    let (user_id, plan_id, a) = board(&pool, "claim-next").await;
    let b = task(&pool, &user_id, &plan_id, "B").await;
    let c = task(&pool, &user_id, &plan_id, "C").await;
    let d = task(&pool, &user_id, &plan_id, "D").await;
    plan::add_task_dependency(&pool, &user_id, &plan_id, &b, &a)
        .await
        .unwrap()
        .unwrap();
    set_status(&pool, &c, "blocked").await;
    let agent = run(&pool, &user_id, &plan_id, "a").await;
    // When
    let first = coordination::claim_next_task(&pool, &user_id, &plan_id, &agent.id, 600, None)
        .await
        .unwrap()
        .unwrap();
    let second = coordination::claim_next_task(&pool, &user_id, &plan_id, &agent.id, 600, None)
        .await
        .unwrap()
        .unwrap();
    let third = coordination::claim_next_task(&pool, &user_id, &plan_id, &agent.id, 600, None)
        .await
        .unwrap();
    // Then B (dependency unfinished) and C (blocked) are skipped, and nothing is left
    assert_eq!(first.1.id, a);
    assert_eq!(second.1.id, d);
    assert!(third.is_none());
    // And finishing A frees B
    set_status(&pool, &a, "done").await;
    let fourth = coordination::claim_next_task(&pool, &user_id, &plan_id, &agent.id, 600, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fourth.1.id, b);
}

#[sqlx::test]
async fn claim_next_skips_task_overlapping_live_claim(pool: sqlx::PgPool) {
    // Given A (crates/x/**) claimed by run 1, B (one file under it) and C (web/**)
    let (user_id, plan_id, a) = board(&pool, "claim-overlap").await;
    let b = task(&pool, &user_id, &plan_id, "B").await;
    let c = task(&pool, &user_id, &plan_id, "C").await;
    for (id, p) in [
        (&a, "crates/x/**"),
        (&b, "crates/x/src/lib.rs"),
        (&c, "web/**"),
    ] {
        sqlx::query("UPDATE plan_task SET paths = ARRAY[$2] WHERE id = $1")
            .bind(id)
            .bind(p)
            .execute(&pool)
            .await
            .unwrap();
    }
    let run1 = run(&pool, &user_id, &plan_id, "one").await;
    let run2 = run(&pool, &user_id, &plan_id, "two").await;
    coordination::claim_task(&pool, &user_id, &plan_id, &a, &run1.id, 600)
        .await
        .unwrap();
    // When run 2 claims next
    let got = coordination::claim_next_task(&pool, &user_id, &plan_id, &run2.id, 600, None)
        .await
        .unwrap()
        .unwrap();
    // Then B is skipped and C is taken
    assert_eq!(got.1.id, c);
    // And explicit claim of B is rejected with the same guard
    let err = coordination::claim_task(&pool, &user_id, &plan_id, &b, &run2.id, 600)
        .await
        .unwrap_err();
    assert!(conflict_message(err).contains("task overlaps paths of task"));
    // While a non-overlapping explicit claim and a renewal of A still work
    coordination::claim_task(&pool, &user_id, &plan_id, &c, &run2.id, 600)
        .await
        .unwrap();
    coordination::claim_task(&pool, &user_id, &plan_id, &a, &run1.id, 600)
        .await
        .unwrap();
}

#[sqlx::test]
async fn claim_next_with_a_space_skips_tasks_of_other_spaces(pool: sqlx::PgPool) {
    // Given tasks for space A, space B and no space (in that order)
    let (user_id, plan_id, first) = board(&pool, "claim-space").await;
    let mut ids = vec![];
    for name in ["a", "b"] {
        let id = fubbik_db::new_id();
        sqlx::query("INSERT INTO space (id, name, kind, user_id) VALUES ($1, $2, 'wiki', $3)")
            .bind(&id)
            .bind(name)
            .bind(&user_id)
            .execute(&pool)
            .await
            .unwrap();
        ids.push(id);
    }
    let (space_a, space_b) = (ids[0].clone(), ids[1].clone());
    sqlx::query("UPDATE plan_task SET space_id = $2 WHERE id = $1")
        .bind(&first)
        .bind(&space_b)
        .execute(&pool)
        .await
        .unwrap();
    let in_a = task(&pool, &user_id, &plan_id, "in a").await;
    sqlx::query("UPDATE plan_task SET space_id = $2 WHERE id = $1")
        .bind(&in_a)
        .bind(&space_a)
        .execute(&pool)
        .await
        .unwrap();
    let free = task(&pool, &user_id, &plan_id, "free").await;
    let agent = run(&pool, &user_id, &plan_id, "a").await;
    // When claiming for space A
    let one =
        coordination::claim_next_task(&pool, &user_id, &plan_id, &agent.id, 600, Some(&space_a))
            .await
            .unwrap()
            .unwrap();
    let two =
        coordination::claim_next_task(&pool, &user_id, &plan_id, &agent.id, 600, Some(&space_a))
            .await
            .unwrap()
            .unwrap();
    let three =
        coordination::claim_next_task(&pool, &user_id, &plan_id, &agent.id, 600, Some(&space_a))
            .await
            .unwrap();
    // Then the space-B task is skipped and the unscoped one is allowed
    assert_eq!(one.1.id, in_a);
    assert_eq!(two.1.id, free);
    assert!(three.is_none());
    // And an unfiltered claim still gets the space-B task
    let any = coordination::claim_next_task(&pool, &user_id, &plan_id, &agent.id, 600, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(any.1.id, first);
    assert_eq!(any.1.space_id.as_deref(), Some(space_b.as_str()));
}

#[sqlx::test]
async fn concurrent_claim_next_gives_each_agent_a_different_task(pool: sqlx::PgPool) {
    // Given two ready tasks and two agents
    let (user_id, plan_id, _) = board(&pool, "claim-next-race").await;
    task(&pool, &user_id, &plan_id, "Second").await;
    let a = run(&pool, &user_id, &plan_id, "a").await;
    let b = run(&pool, &user_id, &plan_id, "b").await;
    // When both claim concurrently
    let (left, right) = tokio::join!(
        coordination::claim_next_task(&pool, &user_id, &plan_id, &a.id, 600, None),
        coordination::claim_next_task(&pool, &user_id, &plan_id, &b.id, 600, None)
    );
    // Then each wins a distinct task
    let left = left.unwrap().unwrap();
    let right = right.unwrap().unwrap();
    assert_ne!(left.1.id, right.1.id);
}

#[sqlx::test]
async fn reaper_abandons_silent_runs_without_live_claims_and_rejoin_revives(pool: sqlx::PgPool) {
    // Given a silent run, a silent run with a live claim, and a fresh run
    let (user_id, plan_id, task_id) = board(&pool, "reaper").await;
    let silent = run(&pool, &user_id, &plan_id, "silent").await;
    let holder = run(&pool, &user_id, &plan_id, "holder").await;
    let fresh = run(&pool, &user_id, &plan_id, "fresh").await;
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &holder.id, 600)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE agent_run SET last_heartbeat_at = now() - interval '2 hours' WHERE id = ANY($1)",
    )
    .bind(vec![silent.id.clone(), holder.id.clone()])
    .execute(&pool)
    .await
    .unwrap();
    // claim_task refreshed the holder's heartbeat; make it stale again
    // When
    let reaped = coordination::reap_stale_runs(&pool, std::time::Duration::from_secs(1800))
        .await
        .unwrap();
    // Then only the silent run without a claim is abandoned, with a journal note
    assert_eq!(reaped.len(), 1);
    assert_eq!(reaped[0].run_id, silent.id);
    let runs = coordination::list_runs(&pool, &user_id, &plan_id)
        .await
        .unwrap();
    let status = |id: &str| runs.iter().find(|r| r.id == id).unwrap().status.clone();
    assert_eq!(status(&silent.id), "abandoned");
    assert_eq!(status(&holder.id), "active");
    assert_eq!(status(&fresh.id), "active");
    let entries = coordination::list_entries_after(&pool, &user_id, &plan_id, None, 0, 50)
        .await
        .unwrap();
    assert!(entries.iter().any(|e| e.kind == "system"
        && e.author_run_id == silent.id
        && e.body.contains("went silent")));
    // And reconnecting through the same external key flips it back to active
    let back = run(&pool, &user_id, &plan_id, "silent").await;
    assert_eq!(back.id, silent.id);
    assert_eq!(back.status, "active");
}

#[sqlx::test]
async fn claim_and_entry_writes_refresh_the_heartbeat(pool: sqlx::PgPool) {
    // Given a run with an old heartbeat
    let (user_id, plan_id, task_id) = board(&pool, "heartbeat").await;
    let agent = run(&pool, &user_id, &plan_id, "a").await;
    let age = |pool: sqlx::PgPool, id: String| async move {
        sqlx::query_scalar::<_, bool>(
            "SELECT last_heartbeat_at < now() - interval '1 hour' FROM agent_run WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let backdate = || async {
        sqlx::query(
            "UPDATE agent_run SET last_heartbeat_at = now() - interval '2 hours' WHERE id = $1",
        )
        .bind(&agent.id)
        .execute(&pool)
        .await
        .unwrap();
    };
    backdate().await;
    assert!(age(pool.clone(), agent.id.clone()).await);
    // When claiming, then renewing, then writing an entry
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &agent.id, 600)
        .await
        .unwrap();
    assert!(!age(pool.clone(), agent.id.clone()).await);
    backdate().await;
    coordination::renew_task(&pool, &user_id, &plan_id, &task_id, &agent.id, 600)
        .await
        .unwrap();
    assert!(!age(pool.clone(), agent.id.clone()).await);
    backdate().await;
    coordination::append_entry(
        &pool,
        &user_id,
        &plan_id,
        coordination::NewEntry {
            task_id: None,
            author_run_id: agent.id.clone(),
            recipient_run_id: None,
            reply_to_id: None,
            kind: "note".into(),
            body: "alive".into(),
            metadata: serde_json::json!({}),
            client_mutation_id: "hb-1".into(),
        },
    )
    .await
    .unwrap();
    // Then each refreshed it
    assert!(!age(pool.clone(), agent.id.clone()).await);
}

#[sqlx::test]
async fn read_board_waiting_wakes_on_a_new_entry_and_times_out_when_idle(pool: sqlx::PgPool) {
    // Given a run and a board with no entries
    let (user_id, plan_id, _) = board(&pool, "longpoll").await;
    let agent = run(&pool, &user_id, &plan_id, "a").await;
    let started = std::time::Instant::now();
    // When nothing happens, the call returns after the wait
    let idle = coordination::read_board_waiting(
        &pool,
        &user_id,
        &plan_id,
        None,
        0,
        100,
        std::time::Duration::from_millis(300),
    )
    .await
    .unwrap();
    assert!(idle.entries.is_empty());
    assert!(started.elapsed() >= std::time::Duration::from_millis(250));
    // When an entry lands during the wait, it returns early with the entry
    let writer = {
        let pool = pool.clone();
        let user_id = user_id.clone();
        let plan_id = plan_id.clone();
        let run_id = agent.id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            coordination::append_entry(
                &pool,
                &user_id,
                &plan_id,
                coordination::NewEntry {
                    task_id: None,
                    author_run_id: run_id,
                    recipient_run_id: None,
                    reply_to_id: None,
                    kind: "note".into(),
                    body: "wake up".into(),
                    metadata: serde_json::json!({}),
                    client_mutation_id: "wake-1".into(),
                },
            )
            .await
            .unwrap();
        })
    };
    let started = std::time::Instant::now();
    let woken = coordination::read_board_waiting(
        &pool,
        &user_id,
        &plan_id,
        None,
        0,
        100,
        std::time::Duration::from_secs(20),
    )
    .await
    .unwrap();
    writer.await.unwrap();
    // Then
    assert_eq!(woken.entries.len(), 1);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[sqlx::test]
async fn active_runs_list_claims_and_unanswered_questions(pool: sqlx::PgPool) {
    // Given a root asking a question of a worker that holds a claim
    let (user_id, plan_id, task_id) = board(&pool, "active").await;
    let root = run(&pool, &user_id, &plan_id, "root").await;
    let worker = run(&pool, &user_id, &plan_id, "worker").await;
    let finished = run(&pool, &user_id, &plan_id, "done").await;
    coordination::ack_run(
        &pool,
        &user_id,
        &plan_id,
        &finished.id,
        0,
        Some("finished"),
        None,
    )
    .await
    .unwrap();
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &worker.id, 600)
        .await
        .unwrap();
    coordination::append_entry(
        &pool,
        &user_id,
        &plan_id,
        coordination::NewEntry {
            task_id: None,
            author_run_id: root.id.clone(),
            recipient_run_id: Some(worker.id.clone()),
            reply_to_id: None,
            kind: "question".into(),
            body: "Which db?".into(),
            metadata: serde_json::json!({}),
            client_mutation_id: "q-1".into(),
        },
    )
    .await
    .unwrap();
    // When
    let active = coordination::list_active_runs(&pool, &user_id, None)
        .await
        .unwrap();
    // Then finished runs are omitted, and counts and claims line up
    assert_eq!(active.len(), 2);
    let root_row = active.iter().find(|r| r.run_id == root.id).unwrap();
    let worker_row = active.iter().find(|r| r.run_id == worker.id).unwrap();
    assert_eq!(root_row.questions_asked, 1);
    assert_eq!(worker_row.questions_awaiting_answer, 1);
    assert_eq!(worker_row.claims.len(), 1);
    assert_eq!(worker_row.plan_title, "Coordinate work");
    // And a space filter that matches nothing returns nothing
    let none = coordination::list_active_runs(&pool, &user_id, Some("no-such-space"))
        .await
        .unwrap();
    assert!(none.is_empty());
}

#[sqlx::test]
async fn concurrent_claim_next_never_returns_a_spurious_conflict(pool: sqlx::PgPool) {
    // Given six ready tasks and six agents
    let (user_id, plan_id, _) = board(&pool, "claim-next-stress").await;
    for i in 0..5 {
        task(&pool, &user_id, &plan_id, &format!("T{i}")).await;
    }
    let mut runs = Vec::new();
    for i in 0..6 {
        runs.push(run(&pool, &user_id, &plan_id, &format!("w{i}")).await);
    }
    // When all claim at once
    let mut set = tokio::task::JoinSet::new();
    for r in runs {
        let (pool, user_id, plan_id) = (pool.clone(), user_id.clone(), plan_id.clone());
        set.spawn(async move {
            coordination::claim_next_task(&pool, &user_id, &plan_id, &r.id, 600, None).await
        });
    }
    // Then every agent gets a distinct task and none fails with a conflict
    let mut ids = std::collections::HashSet::new();
    while let Some(res) = set.join_next().await {
        let claimed = res.unwrap().unwrap().expect("a task was ready");
        assert!(ids.insert(claimed.1.id));
    }
    assert_eq!(ids.len(), 6);
}

#[sqlx::test]
async fn reading_the_board_with_a_run_id_is_a_heartbeat_and_revives_abandoned_runs(
    pool: sqlx::PgPool,
) {
    // Given an abandoned run with an old heartbeat
    let (user_id, plan_id, _) = board(&pool, "read-heartbeat").await;
    let agent = run(&pool, &user_id, &plan_id, "a").await;
    sqlx::query(
        "UPDATE agent_run SET status = 'abandoned', last_heartbeat_at = now() - interval '2 hours' WHERE id = $1",
    )
    .bind(&agent.id)
    .execute(&pool)
    .await
    .unwrap();
    // When it reads the board with its run id
    coordination::read_board_waiting(
        &pool,
        &user_id,
        &plan_id,
        Some(&agent.id),
        0,
        10,
        std::time::Duration::ZERO,
    )
    .await
    .unwrap();
    // Then it is active again with a fresh heartbeat
    let (status, fresh): (String, bool) = sqlx::query_as(
        "SELECT status, last_heartbeat_at > now() - interval '1 minute' FROM agent_run WHERE id = $1",
    )
    .bind(&agent.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "active");
    assert!(fresh);
}

async fn run_with_caps(
    pool: &sqlx::PgPool,
    user_id: &str,
    plan_id: &str,
    handle: &str,
    caps: &[&str],
) -> coordination::AgentRun {
    coordination::join_run(
        pool,
        user_id,
        plan_id,
        coordination::JoinRun {
            handle: handle.into(),
            parent_run_id: None,
            external_key: Some(format!("test/{handle}")),
            capabilities: caps.iter().map(|c| c.to_string()).collect(),
            metadata: serde_json::json!({}),
        },
    )
    .await
    .unwrap()
}

async fn set_profile(pool: &sqlx::PgPool, task_id: &str, profile: &str) {
    sqlx::query("UPDATE plan_task SET agent_profile = $2 WHERE id = $1")
        .bind(task_id)
        .bind(profile)
        .execute(pool)
        .await
        .unwrap();
}

async fn set_assignee(pool: &sqlx::PgPool, task_id: &str, run_id: &str) {
    sqlx::query("UPDATE plan_task SET assigned_run_id = $2 WHERE id = $1")
        .bind(task_id)
        .bind(run_id)
        .execute(pool)
        .await
        .unwrap();
}

#[sqlx::test]
async fn assigned_task_only_claimable_by_assignee(pool: sqlx::PgPool) {
    // Given a task assigned to run A
    let (user_id, plan_id, task_id) = board(&pool, "assigned-only").await;
    let a = run(&pool, &user_id, &plan_id, "a").await;
    let b = run(&pool, &user_id, &plan_id, "b").await;
    set_assignee(&pool, &task_id, &a.id).await;
    // When run B tries to claim it
    let err = coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &b.id, 600)
        .await
        .unwrap_err();
    // Then it conflicts, claim_next skips it, and A can claim it
    assert!(conflict_message(err).contains("assigned to run"));
    let next = coordination::claim_next_task(&pool, &user_id, &plan_id, &b.id, 600, None)
        .await
        .unwrap();
    assert!(next.is_none());
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &a.id, 600)
        .await
        .unwrap();
}

#[sqlx::test]
async fn profile_task_needs_matching_capability(pool: sqlx::PgPool) {
    // Given a task that needs the sonnet profile
    let (user_id, plan_id, task_id) = board(&pool, "profile-cap").await;
    set_profile(&pool, &task_id, "sonnet").await;
    let haiku = run_with_caps(&pool, &user_id, &plan_id, "h", &["haiku"]).await;
    let sonnet = run_with_caps(&pool, &user_id, &plan_id, "s", &["sonnet"]).await;
    // When a haiku run asks for work
    let none = coordination::claim_next_task(&pool, &user_id, &plan_id, &haiku.id, 600, None)
        .await
        .unwrap();
    let err = coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &haiku.id, 600)
        .await
        .unwrap_err();
    // Then it gets nothing, while the sonnet run gets the task
    assert!(none.is_none());
    let msg = conflict_message(err);
    assert!(msg.contains("needs agent profile sonnet"), "{msg}");
    let got = coordination::claim_next_task(&pool, &user_id, &plan_id, &sonnet.id, 600, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.1.id, task_id);
}

#[sqlx::test]
async fn claim_next_prefers_tasks_assigned_to_caller(pool: sqlx::PgPool) {
    // Given an unassigned task at order 1 and a task at order 2 assigned to the caller
    let (user_id, plan_id, first) = board(&pool, "prefer-assigned").await;
    let second = task(&pool, &user_id, &plan_id, "Second").await;
    let me = run(&pool, &user_id, &plan_id, "me").await;
    set_assignee(&pool, &second, &me.id).await;
    // When
    let got = coordination::claim_next_task(&pool, &user_id, &plan_id, &me.id, 600, None)
        .await
        .unwrap()
        .unwrap();
    // Then the assigned task wins over the lower-order one
    assert_eq!(got.1.id, second);
    assert_ne!(got.1.id, first);
}

#[sqlx::test]
async fn task_assigned_to_abandoned_run_is_claimable_again(pool: sqlx::PgPool) {
    // Given a task assigned to a run that was abandoned
    let (user_id, plan_id, task_id) = board(&pool, "abandoned-assignee").await;
    let dead = run(&pool, &user_id, &plan_id, "dead").await;
    let other = run(&pool, &user_id, &plan_id, "other").await;
    set_assignee(&pool, &task_id, &dead.id).await;
    sqlx::query("UPDATE agent_run SET status = 'abandoned' WHERE id = $1")
        .bind(&dead.id)
        .execute(&pool)
        .await
        .unwrap();
    // When another run asks for work
    let got = coordination::claim_next_task(&pool, &user_id, &plan_id, &other.id, 600, None)
        .await
        .unwrap()
        .unwrap();
    // Then it gets the task
    assert_eq!(got.1.id, task_id);
}

#[sqlx::test]
async fn claim_next_honours_profile_not_in_config(pool: sqlx::PgPool) {
    // Given a task whose profile is no longer configured anywhere
    let (user_id, plan_id, task_id) = board(&pool, "retired-profile").await;
    set_profile(&pool, &task_id, "retired").await;
    let agent = run_with_caps(&pool, &user_id, &plan_id, "r", &["retired"]).await;
    // When a run carrying that capability asks for work
    let got = coordination::claim_next_task(&pool, &user_id, &plan_id, &agent.id, 600, None)
        .await
        .unwrap()
        .unwrap();
    // Then the repo layer does not consult config and hands it over
    assert_eq!(got.1.id, task_id);
}

#[sqlx::test]
async fn assign_writes_decision_entry(pool: sqlx::PgPool) {
    // Given an orchestrator run and a worker run
    let (user_id, plan_id, task_id) = board(&pool, "assign-entry").await;
    let boss = run(&pool, &user_id, &plan_id, "boss").await;
    let worker = run(&pool, &user_id, &plan_id, "worker").await;
    let assignment = || coordination::Assignment {
        agent_profile: Some(Some("sonnet".into())),
        assignee_run_id: Some(Some(worker.id.clone())),
    };
    // When the task is assigned
    let (task, entry) = coordination::assign_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &boss.id,
        assignment(),
        "m1",
    )
    .await
    .unwrap();
    // Then the task and a decision entry record it, and a retry returns the same entry
    assert_eq!(task.agent_profile.as_deref(), Some("sonnet"));
    assert_eq!(task.assigned_run_id.as_deref(), Some(worker.id.as_str()));
    assert_eq!(entry.kind, "decision");
    assert_eq!(entry.metadata.0["assignment"]["agentProfile"], "sonnet");
    let (_, again) = coordination::assign_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &boss.id,
        assignment(),
        "m1",
    )
    .await
    .unwrap();
    assert_eq!(again.id, entry.id);
    // And null clears while absent leaves unchanged
    let (cleared, _) = coordination::assign_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &boss.id,
        coordination::Assignment {
            agent_profile: Some(None),
            assignee_run_id: None,
        },
        "m2",
    )
    .await
    .unwrap();
    assert_eq!(cleared.agent_profile, None);
    assert_eq!(cleared.assigned_run_id.as_deref(), Some(worker.id.as_str()));
}

async fn set_gate(pool: &sqlx::PgPool, plan_id: &str, on: bool) {
    sqlx::query(
        "UPDATE plan SET metadata = jsonb_build_object('reviewGate', $2::bool) WHERE id = $1",
    )
    .bind(plan_id)
    .bind(on)
    .execute(pool)
    .await
    .unwrap();
}

async fn worker_to_review(
    pool: &sqlx::PgPool,
    user_id: &str,
    plan_id: &str,
    task_id: &str,
    worker: &coordination::AgentRun,
) -> plan::PlanTask {
    coordination::claim_task(pool, user_id, plan_id, task_id, &worker.id, 600)
        .await
        .unwrap();
    coordination::transition_claimed_task(
        pool,
        user_id,
        plan_id,
        task_id,
        &worker.id,
        "review",
        Some("ready"),
        &format!(
            "to-review-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ),
    )
    .await
    .unwrap()
    .0
}

#[sqlx::test]
async fn worker_review_releases_claim(pool: sqlx::PgPool) {
    // Given a worker holding a claim
    let (user_id, plan_id, task_id) = board(&pool, "review-release").await;
    let worker = run_with_caps(&pool, &user_id, &plan_id, "worker", &["sonnet"]).await;
    // When it moves the task to review
    let task = worker_to_review(&pool, &user_id, &plan_id, &task_id, &worker).await;
    // Then the claim is released and the worker is recorded
    assert_eq!(task.status, "review");
    assert_eq!(task.metadata.0["lastWorkerRunId"], worker.id.as_str());
    assert!(
        coordination::list_claims(&pool, &user_id, &plan_id)
            .await
            .unwrap()
            .is_empty()
    );
    // And nobody can claim a task under review
    let other = run(&pool, &user_id, &plan_id, "other").await;
    let err = coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &other.id, 600)
        .await
        .unwrap_err();
    assert!(conflict_message(err).contains("review"));
}

#[sqlx::test]
async fn worker_done_rejected_when_gate_on(pool: sqlx::PgPool) {
    // Given a plan with the review gate on
    let (user_id, plan_id, task_id) = board(&pool, "gate-on").await;
    set_gate(&pool, &plan_id, true).await;
    let worker = run(&pool, &user_id, &plan_id, "worker").await;
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &worker.id, 600)
        .await
        .unwrap();
    // When the worker moves the task straight to done
    let err = coordination::transition_claimed_task(
        &pool, &user_id, &plan_id, &task_id, &worker.id, "done", None, "d1",
    )
    .await
    .unwrap_err();
    // Then it is rejected with the exact message
    match err {
        fubbik_core::error::AppError::Validation(m) => {
            assert_eq!(m, "this plan has a review gate: move the task to review")
        }
        other => panic!("expected validation, got {other:?}"),
    }
}

#[sqlx::test]
async fn review_endpoint_works_with_gate_off(pool: sqlx::PgPool) {
    // Given a task in review on a plan whose gate is off
    let (user_id, plan_id, task_id) = board(&pool, "gate-off").await;
    set_gate(&pool, &plan_id, false).await;
    let worker = run(&pool, &user_id, &plan_id, "worker").await;
    let boss = run_with_caps(&pool, &user_id, &plan_id, "boss", &["orchestrate"]).await;
    worker_to_review(&pool, &user_id, &plan_id, &task_id, &worker).await;
    // When the orchestrator approves
    let (task, entry) = coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &boss.id,
        coordination::Verdict::Approve,
        Some("lgtm"),
        "r1",
    )
    .await
    .unwrap();
    // Then the task is done and the decision entry carries the verdict
    assert_eq!(task.status, "done");
    assert_eq!(entry.kind, "decision");
    assert_eq!(entry.metadata.0["verdict"], "approved");
    assert_eq!(entry.metadata.0["workerRunId"], worker.id.as_str());
    assert!(entry.metadata.0["profile"].is_null());
    // And a retry returns the same entry
    let (_, again) = coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &boss.id,
        coordination::Verdict::Approve,
        Some("lgtm"),
        "r1",
    )
    .await
    .unwrap();
    assert_eq!(again.id, entry.id);
}

#[sqlx::test]
async fn approve_unblocks_dependents(pool: sqlx::PgPool) {
    // Given B (blocked) depends on A, and A is in review
    let (user_id, plan_id, a) = board(&pool, "approve-unblock").await;
    let b = task(&pool, &user_id, &plan_id, "B").await;
    plan::add_task_dependency(&pool, &user_id, &plan_id, &b, &a)
        .await
        .unwrap();
    set_status(&pool, &b, "blocked").await;
    set_gate(&pool, &plan_id, true).await;
    let worker = run(&pool, &user_id, &plan_id, "worker").await;
    let boss = run_with_caps(&pool, &user_id, &plan_id, "boss", &["orchestrate"]).await;
    worker_to_review(&pool, &user_id, &plan_id, &a, &worker).await;
    // Then B stays blocked while A is in review
    let b_task = plan::find_task_by_id(&pool, &user_id, &plan_id, &b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b_task.status, "blocked");
    // When A is approved
    coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &a,
        &boss.id,
        coordination::Verdict::Approve,
        None,
        "r1",
    )
    .await
    .unwrap();
    // Then B becomes pending
    let b_task = plan::find_task_by_id(&pool, &user_id, &plan_id, &b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b_task.status, "pending");
}

#[sqlx::test]
async fn changes_requested_reassigns_last_worker(pool: sqlx::PgPool) {
    // Given a task in review whose worker has since finished
    let (user_id, plan_id, task_id) = board(&pool, "changes").await;
    let worker = run_with_caps(&pool, &user_id, &plan_id, "worker", &["sonnet"]).await;
    let boss = run_with_caps(&pool, &user_id, &plan_id, "boss", &["orchestrate"]).await;
    worker_to_review(&pool, &user_id, &plan_id, &task_id, &worker).await;
    // When changes are requested
    let (task, entry) = coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &boss.id,
        coordination::Verdict::ChangesRequested,
        Some("add tests"),
        "r1",
    )
    .await
    .unwrap();
    // Then it is pending and assigned back to that worker
    assert_eq!(task.status, "pending");
    assert_eq!(task.assigned_run_id.as_deref(), Some(worker.id.as_str()));
    assert_eq!(entry.metadata.0["verdict"], "changes_requested");
    assert_eq!(entry.metadata.0["profile"], "sonnet");
    assert_eq!(entry.body, "add tests");
    // And the worker can claim it again
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &worker.id, 600)
        .await
        .unwrap();
}

#[sqlx::test]
async fn review_requires_reviewer_capability(pool: sqlx::PgPool) {
    // Given a task in review by a worker with a parent run
    let (user_id, plan_id, task_id) = board(&pool, "reviewer").await;
    let parent = run(&pool, &user_id, &plan_id, "parent").await;
    let worker = coordination::join_run(
        &pool,
        &user_id,
        &plan_id,
        coordination::JoinRun {
            handle: "worker".into(),
            parent_run_id: Some(parent.id.clone()),
            external_key: Some("test/worker".into()),
            capabilities: vec![],
            metadata: serde_json::json!({}),
        },
    )
    .await
    .unwrap();
    let stranger = run(&pool, &user_id, &plan_id, "stranger").await;
    let reviewer = run_with_caps(&pool, &user_id, &plan_id, "rev", &["review"]).await;
    worker_to_review(&pool, &user_id, &plan_id, &task_id, &worker).await;
    // When a plain run reviews
    let err = coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &stranger.id,
        coordination::Verdict::Approve,
        None,
        "r0",
    )
    .await
    .unwrap_err();
    // Then it is refused
    assert!(conflict_message(err).contains("may not review this task"));
    // And the worker may not review itself
    assert!(
        coordination::review_task(
            &pool,
            &user_id,
            &plan_id,
            &task_id,
            &worker.id,
            coordination::Verdict::Approve,
            None,
            "r00",
        )
        .await
        .is_err()
    );
    // When the parent run changes its mind and a reviewer-capability run approves, both work
    coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &parent.id,
        coordination::Verdict::ChangesRequested,
        None,
        "r1",
    )
    .await
    .unwrap();
    worker_to_review(&pool, &user_id, &plan_id, &task_id, &worker).await;
    let (task, _) = coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &reviewer.id,
        coordination::Verdict::Approve,
        None,
        "r2",
    )
    .await
    .unwrap();
    assert_eq!(task.status, "done");
}

async fn ask(
    pool: &sqlx::PgPool,
    user_id: &str,
    plan_id: &str,
    author: &str,
    recipient: Option<&str>,
    metadata: serde_json::Value,
    key: &str,
) -> coordination::CoordinationEntry {
    coordination::append_entry(
        pool,
        user_id,
        plan_id,
        coordination::NewEntry {
            task_id: None,
            author_run_id: author.into(),
            recipient_run_id: recipient.map(String::from),
            reply_to_id: None,
            kind: "question".into(),
            body: "Which db?".into(),
            metadata,
            client_mutation_id: key.into(),
        },
    )
    .await
    .unwrap()
}

async fn backdate(pool: &sqlx::PgPool, entry_id: &str, minutes: i32) {
    sqlx::query(
        "UPDATE coordination_entry SET created_at = now() - make_interval(mins => $2) WHERE id = $1",
    )
    .bind(entry_id)
    .bind(minutes)
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test]
async fn flagged_question_escalates(pool: sqlx::PgPool) {
    let (user_id, plan_id, _) = board(&pool, "esc-flag").await;
    let worker = run(&pool, &user_id, &plan_id, "worker").await;
    let plain = ask(
        &pool,
        &user_id,
        &plan_id,
        &worker.id,
        None,
        serde_json::json!({}),
        "q-plain",
    )
    .await;
    let flagged = ask(
        &pool,
        &user_id,
        &plan_id,
        &worker.id,
        None,
        serde_json::json!({"escalate": true}),
        "q-flag",
    )
    .await;
    let esc = coordination::list_escalations(&pool, &user_id)
        .await
        .unwrap();
    assert_eq!(esc.len(), 1);
    assert_eq!(esc[0].entry.id, flagged.id);
    assert_ne!(esc[0].entry.id, plain.id);
    assert_eq!(esc[0].plan_id, plan_id);
    assert_eq!(esc[0].plan_title, "Coordinate work");
    assert!(esc[0].age_seconds >= 0);
}

#[sqlx::test]
async fn old_directed_question_escalates(pool: sqlx::PgPool) {
    let (user_id, plan_id, _) = board(&pool, "esc-old").await;
    let root = run(&pool, &user_id, &plan_id, "root").await;
    let worker = run(&pool, &user_id, &plan_id, "worker").await;
    let fresh = ask(
        &pool,
        &user_id,
        &plan_id,
        &root.id,
        Some(&worker.id),
        serde_json::json!({}),
        "q-fresh",
    )
    .await;
    let old = ask(
        &pool,
        &user_id,
        &plan_id,
        &root.id,
        Some(&worker.id),
        serde_json::json!({}),
        "q-old",
    )
    .await;
    backdate(&pool, &old.id, 16).await;
    let esc = coordination::list_escalations(&pool, &user_id)
        .await
        .unwrap();
    assert_eq!(esc.len(), 1);
    assert_eq!(esc[0].entry.id, old.id);
    assert!(esc[0].age_seconds >= 16 * 60);
    assert_ne!(esc[0].entry.id, fresh.id);
}

#[sqlx::test]
async fn answered_question_does_not_escalate(pool: sqlx::PgPool) {
    let (user_id, plan_id, _) = board(&pool, "esc-ans").await;
    let worker = run(&pool, &user_id, &plan_id, "worker").await;
    let human = run(&pool, &user_id, &plan_id, "human").await;
    let q = ask(
        &pool,
        &user_id,
        &plan_id,
        &worker.id,
        None,
        serde_json::json!({"escalate": true}),
        "q-1",
    )
    .await;
    coordination::append_entry(
        &pool,
        &user_id,
        &plan_id,
        coordination::NewEntry {
            task_id: None,
            author_run_id: human.id.clone(),
            recipient_run_id: None,
            reply_to_id: Some(q.id.clone()),
            kind: "answer".into(),
            body: "Postgres".into(),
            metadata: serde_json::json!({}),
            client_mutation_id: "a-1".into(),
        },
    )
    .await
    .unwrap();
    let esc = coordination::list_escalations(&pool, &user_id)
        .await
        .unwrap();
    assert!(esc.is_empty());
}

#[sqlx::test]
async fn question_to_abandoned_run_escalates(pool: sqlx::PgPool) {
    let (user_id, plan_id, _) = board(&pool, "esc-aband").await;
    let root = run(&pool, &user_id, &plan_id, "root").await;
    let worker = run(&pool, &user_id, &plan_id, "worker").await;
    let q = ask(
        &pool,
        &user_id,
        &plan_id,
        &root.id,
        Some(&worker.id),
        serde_json::json!({}),
        "q-1",
    )
    .await;
    assert!(
        coordination::list_escalations(&pool, &user_id)
            .await
            .unwrap()
            .is_empty()
    );
    coordination::ack_run(
        &pool,
        &user_id,
        &plan_id,
        &worker.id,
        0,
        Some("abandoned"),
        None,
    )
    .await
    .unwrap();
    let esc = coordination::list_escalations(&pool, &user_id)
        .await
        .unwrap();
    assert_eq!(esc.len(), 1);
    assert_eq!(esc[0].entry.id, q.id);
}

#[sqlx::test]
async fn concurrent_claim_next_never_double_claims_overlapping_tasks(pool: sqlx::PgPool) {
    // Given two ready tasks touching the same files and two runs
    let (user_id, plan_id, a) = board(&pool, "claim-overlap-race").await;
    let b = task(&pool, &user_id, &plan_id, "B").await;
    for id in [&a, &b] {
        sqlx::query("UPDATE plan_task SET paths = ARRAY['crates/x/**'] WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
    let r1 = run(&pool, &user_id, &plan_id, "one").await;
    let r2 = run(&pool, &user_id, &plan_id, "two").await;
    // When both claim concurrently
    let (left, right) = tokio::join!(
        coordination::claim_next_task(&pool, &user_id, &plan_id, &r1.id, 600, None),
        coordination::claim_next_task(&pool, &user_id, &plan_id, &r2.id, 600, None)
    );
    // Then exactly one gets a claim
    let wins = [left.unwrap(), right.unwrap()]
        .iter()
        .filter(|r| r.is_some())
        .count();
    assert_eq!(wins, 1);
}

#[sqlx::test]
async fn plain_update_to_review_drops_claim_and_records_worker(pool: sqlx::PgPool) {
    // Given a task claimed by a worker
    let (user_id, plan_id, task_id) = board(&pool, "plain-review").await;
    let worker = run_with_caps(&pool, &user_id, &plan_id, "worker", &["sonnet"]).await;
    let boss = run_with_caps(&pool, &user_id, &plan_id, "boss", &["orchestrate"]).await;
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &worker.id, 600)
        .await
        .unwrap();
    // When the owner moves it to review through the plain update
    let task = plan::update_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        None,
        None,
        None,
        None,
        Some("review"),
        None,
    )
    .await
    .unwrap()
    .unwrap();
    // Then the claim is gone and the worker is recorded
    assert_eq!(task.status, "review");
    assert_eq!(task.metadata.0["lastWorkerRunId"], worker.id.as_str());
    let claims: i64 = sqlx::query_scalar("SELECT count(*) FROM plan_task_claim WHERE task_id=$1")
        .bind(&task_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(claims, 0);
    // And changes_requested assigns it back to that worker
    let (task, _) = coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &boss.id,
        coordination::Verdict::ChangesRequested,
        None,
        "pr1",
    )
    .await
    .unwrap();
    assert_eq!(task.assigned_run_id.as_deref(), Some(worker.id.as_str()));
}

#[sqlx::test]
async fn orchestrator_may_review_own_work_but_plain_reviewer_may_not(pool: sqlx::PgPool) {
    // Given a reviewer-capability run that also did the work
    let (user_id, plan_id, task_id) = board(&pool, "self-review").await;
    let me = run_with_caps(&pool, &user_id, &plan_id, "me", &["review"]).await;
    worker_to_review(&pool, &user_id, &plan_id, &task_id, &me).await;
    // When it approves its own work it is refused
    let err = coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &me.id,
        coordination::Verdict::Approve,
        None,
        "s1",
    )
    .await
    .unwrap_err();
    assert!(conflict_message(err).contains("its own work"));
    // But an orchestrator may
    let boss = run_with_caps(&pool, &user_id, &plan_id, "boss", &["orchestrate"]).await;
    let other = task(&pool, &user_id, &plan_id, "Other").await;
    worker_to_review(&pool, &user_id, &plan_id, &other, &boss).await;
    let (task, _) = coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &other,
        &boss.id,
        coordination::Verdict::Approve,
        None,
        "s2",
    )
    .await
    .unwrap();
    assert_eq!(task.status, "done");
}

#[sqlx::test]
async fn read_board_includes_task_metadata(pool: sqlx::PgPool) {
    // Given a worker that moved its task to review (records lastWorkerRunId)
    let (user_id, plan_id, task_id) = board(&pool, "board-metadata").await;
    let worker = run_with_caps(&pool, &user_id, &plan_id, "worker", &["sonnet"]).await;
    worker_to_review(&pool, &user_id, &plan_id, &task_id, &worker).await;
    // When the board is read
    let snapshot = coordination::read_board(&pool, &user_id, &plan_id, None, 0, 100)
        .await
        .unwrap();
    // Then the task carries its metadata
    let task = snapshot.tasks.iter().find(|t| t.id == task_id).unwrap();
    assert_eq!(task.metadata.0["lastWorkerRunId"], worker.id.as_str());
}

fn outcome(profile: &str, tin: i64, tout: i64) -> coordination::RunOutcome {
    coordination::RunOutcome {
        profile: Some(profile.into()),
        tokens_in: Some(tin),
        tokens_out: Some(tout),
        duration_sec: Some(30),
    }
}

#[sqlx::test]
async fn ack_stores_outcome_on_finish(pool: sqlx::PgPool) {
    // Given an active run
    let (user_id, plan_id, _task) = board(&pool, "outcome-finish").await;
    let worker = run_with_caps(&pool, &user_id, &plan_id, "worker", &["sonnet"]).await;
    // When it is acked finished with an outcome
    let acked = coordination::ack_run(
        &pool,
        &user_id,
        &plan_id,
        &worker.id,
        0,
        Some("finished"),
        Some(&outcome("sonnet", 100, 50)),
    )
    .await
    .unwrap();
    // Then the outcome is stored in the run metadata
    assert_eq!(acked.metadata.0["outcome"]["profile"], "sonnet");
    assert_eq!(acked.metadata.0["outcome"]["tokensIn"], 100);
    assert_eq!(acked.metadata.0["outcome"]["tokensOut"], 50);
    assert_eq!(acked.metadata.0["outcome"]["durationSec"], 30);
}

#[sqlx::test]
async fn outcome_ignored_while_active(pool: sqlx::PgPool) {
    // Given an active run
    let (user_id, plan_id, _task) = board(&pool, "outcome-active").await;
    let worker = run_with_caps(&pool, &user_id, &plan_id, "worker", &["sonnet"]).await;
    // When it is acked with an outcome but no terminal status
    let none = coordination::ack_run(
        &pool,
        &user_id,
        &plan_id,
        &worker.id,
        0,
        None,
        Some(&outcome("sonnet", 1, 1)),
    )
    .await
    .unwrap();
    let active = coordination::ack_run(
        &pool,
        &user_id,
        &plan_id,
        &worker.id,
        0,
        Some("active"),
        Some(&outcome("sonnet", 1, 1)),
    )
    .await
    .unwrap();
    // Then nothing is stored
    assert!(none.metadata.0.get("outcome").is_none());
    assert!(active.metadata.0.get("outcome").is_none());
}

#[sqlx::test]
async fn stats_group_runs_and_verdicts_by_profile(pool: sqlx::PgPool) {
    // Given two sonnet runs (one finished with tokens, one abandoned), an opus run, and reviews
    let (user_id, plan_id, task_id) = board(&pool, "stats").await;
    let boss = run_with_caps(&pool, &user_id, &plan_id, "boss", &["orchestrate"]).await;
    let s1 = run_with_caps(&pool, &user_id, &plan_id, "s1", &["sonnet"]).await;
    let s2 = run_with_caps(&pool, &user_id, &plan_id, "s2", &["sonnet"]).await;
    let o1 = run_with_caps(&pool, &user_id, &plan_id, "o1", &["opus"]).await;
    coordination::ack_run(
        &pool,
        &user_id,
        &plan_id,
        &s1.id,
        0,
        Some("finished"),
        Some(&outcome("sonnet", 100, 50)),
    )
    .await
    .unwrap();
    coordination::ack_run(
        &pool,
        &user_id,
        &plan_id,
        &s2.id,
        0,
        Some("abandoned"),
        None,
    )
    .await
    .unwrap();
    coordination::ack_run(&pool, &user_id, &plan_id, &o1.id, 0, Some("finished"), None)
        .await
        .unwrap();
    worker_to_review(&pool, &user_id, &plan_id, &task_id, &s1).await;
    coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &boss.id,
        coordination::Verdict::ChangesRequested,
        None,
        "r1",
    )
    .await
    .unwrap();
    worker_to_review(&pool, &user_id, &plan_id, &task_id, &s1).await;
    coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &boss.id,
        coordination::Verdict::Approve,
        None,
        "r2",
    )
    .await
    .unwrap();
    // When stats are grouped by profile
    let stats = coordination::profile_stats(&pool, &user_id).await.unwrap();
    // Then runs, outcomes, tokens and verdicts are tallied per profile
    let sonnet = stats.iter().find(|s| s.profile == "sonnet").unwrap();
    assert_eq!(sonnet.runs, 2);
    assert_eq!(sonnet.finished, 1);
    assert_eq!(sonnet.abandoned, 1);
    assert_eq!(sonnet.avg_tokens, Some(150.0));
    assert_eq!(sonnet.approved, 1);
    assert_eq!(sonnet.changes_requested, 1);
    let opus = stats.iter().find(|s| s.profile == "opus").unwrap();
    assert_eq!((opus.runs, opus.finished, opus.abandoned), (1, 1, 0));
    assert_eq!(opus.avg_tokens, None);
    assert_eq!((opus.approved, opus.changes_requested), (0, 0));
}

#[sqlx::test]
async fn empty_outcome_does_not_count_toward_avg_tokens(pool: sqlx::PgPool) {
    // Given a run finished with an empty outcome
    let (user_id, plan_id, _task) = board(&pool, "empty-outcome").await;
    let run = run_with_caps(&pool, &user_id, &plan_id, "w", &["haiku"]).await;
    coordination::ack_run(
        &pool,
        &user_id,
        &plan_id,
        &run.id,
        0,
        Some("finished"),
        Some(&coordination::RunOutcome::default()),
    )
    .await
    .unwrap();
    // When stats are read
    let stats = coordination::profile_stats(&pool, &user_id).await.unwrap();
    // Then the run is counted but contributes no token average
    let haiku = stats.iter().find(|s| s.profile == "haiku").unwrap();
    assert_eq!(haiku.finished, 1);
    assert_eq!(haiku.avg_tokens, None);
}

#[sqlx::test]
async fn finished_ack_does_not_overwrite_an_abandoned_run(pool: sqlx::PgPool) {
    // Given an abandoned run
    let (user_id, plan_id, _task) = board(&pool, "stale-ack").await;
    let run = run_with_caps(&pool, &user_id, &plan_id, "w", &["sonnet"]).await;
    coordination::ack_run(
        &pool,
        &user_id,
        &plan_id,
        &run.id,
        0,
        Some("abandoned"),
        None,
    )
    .await
    .unwrap();
    // When a stale finished ack with an outcome arrives
    let acked = coordination::ack_run(
        &pool,
        &user_id,
        &plan_id,
        &run.id,
        0,
        Some("finished"),
        Some(&outcome("sonnet", 5, 5)),
    )
    .await
    .unwrap();
    // Then the run stays abandoned and no outcome is written
    assert_eq!(acked.status, "abandoned");
    assert!(acked.metadata.0.get("outcome").is_none());
}

#[sqlx::test]
async fn task_assigned_to_finished_run_is_claimable_again(pool: sqlx::PgPool) {
    // Given a changes-requested task still assigned to a finished run
    let (user_id, plan_id, task_id) = board(&pool, "finished-assignee").await;
    let done = run(&pool, &user_id, &plan_id, "done").await;
    let other = run(&pool, &user_id, &plan_id, "other").await;
    set_assignee(&pool, &task_id, &done.id).await;
    sqlx::query("UPDATE agent_run SET status = 'finished' WHERE id = $1")
        .bind(&done.id)
        .execute(&pool)
        .await
        .unwrap();
    // When another run claims it
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &other.id, 600)
        .await
        .unwrap();
}

#[sqlx::test]
async fn review_ignores_unknown_worker_run_and_prefers_task_profile(pool: sqlx::PgPool) {
    // Given a task in review whose metadata names a run that does not exist
    let (user_id, plan_id, task_id) = board(&pool, "review-bogus-worker").await;
    let worker = run_with_caps(&pool, &user_id, &plan_id, "worker", &["sonnet"]).await;
    let boss = run_with_caps(&pool, &user_id, &plan_id, "boss", &["orchestrate"]).await;
    worker_to_review(&pool, &user_id, &plan_id, &task_id, &worker).await;
    set_profile(&pool, &task_id, "opus").await;
    sqlx::query("UPDATE plan_task SET metadata = jsonb_set(metadata, '{lastWorkerRunId}', '\"ghost\"') WHERE id = $1")
        .bind(&task_id)
        .execute(&pool)
        .await
        .unwrap();
    // When changes are requested
    let (task, entry) = coordination::review_task(
        &pool,
        &user_id,
        &plan_id,
        &task_id,
        &boss.id,
        coordination::Verdict::ChangesRequested,
        None,
        "r-ghost",
    )
    .await
    .unwrap();
    // Then the ghost id is not bound, and the task's profile labels the verdict
    assert_eq!(task.assigned_run_id, None);
    assert!(entry.metadata.0["workerRunId"].is_null());
    assert_eq!(entry.metadata.0["profile"], "opus");
}

#[sqlx::test]
async fn worker_skipped_rejected_when_gate_on(pool: sqlx::PgPool) {
    // Given a plan with the review gate on
    let (user_id, plan_id, task_id) = board(&pool, "gate-skip").await;
    set_gate(&pool, &plan_id, true).await;
    let worker = run(&pool, &user_id, &plan_id, "worker").await;
    coordination::claim_task(&pool, &user_id, &plan_id, &task_id, &worker.id, 600)
        .await
        .unwrap();
    // When the worker skips the task
    let err = coordination::transition_claimed_task(
        &pool, &user_id, &plan_id, &task_id, &worker.id, "skipped", None, "s1",
    )
    .await
    .unwrap_err();
    // Then it is rejected
    assert!(matches!(err, fubbik_core::error::AppError::Validation(_)));
}

#[sqlx::test]
async fn escalations_skip_completed_plans_and_stats_skip_reserved_words(pool: sqlx::PgPool) {
    // Given a flagged question on a plan that is then completed, and an orchestrate-only run
    let (user_id, plan_id, _) = board(&pool, "esc-done").await;
    let boss = run_with_caps(&pool, &user_id, &plan_id, "boss", &["orchestrate"]).await;
    ask(
        &pool,
        &user_id,
        &plan_id,
        &boss.id,
        None,
        serde_json::json!({"escalate": true}),
        "q-done",
    )
    .await;
    assert_eq!(
        coordination::list_escalations(&pool, &user_id)
            .await
            .unwrap()
            .len(),
        1
    );
    sqlx::query("UPDATE plan SET status = 'completed' WHERE id = $1")
        .bind(&plan_id)
        .execute(&pool)
        .await
        .unwrap();
    // Then it no longer escalates
    assert!(
        coordination::list_escalations(&pool, &user_id)
            .await
            .unwrap()
            .is_empty()
    );
    // And the orchestrate run is not a stats profile
    let stats = coordination::profile_stats(&pool, &user_id).await.unwrap();
    assert!(stats.iter().all(|s| s.profile != "orchestrate"));
}
