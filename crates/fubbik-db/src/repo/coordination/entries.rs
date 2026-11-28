//! The append-only coordination journal.

use super::*;

pub(super) fn same_entry(existing: &CoordinationEntry, input: &NewEntry) -> bool {
    existing.task_id == input.task_id
        && existing.author_run_id == input.author_run_id
        && existing.recipient_run_id == input.recipient_run_id
        && existing.reply_to_id == input.reply_to_id
        && existing.kind == input.kind
        && existing.body == input.body.trim()
        && existing.metadata.0 == input.metadata
}

pub async fn append_entry(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    input: NewEntry,
) -> AppResult<CoordinationEntry> {
    if !ENTRY_KINDS.contains(&input.kind.as_str()) {
        return Err(AppError::Validation(format!(
            "Invalid coordination entry kind: {}",
            input.kind
        )));
    }
    if input.body.trim().is_empty() || input.client_mutation_id.trim().is_empty() {
        return Err(AppError::Validation(
            "Entry body and clientMutationId are required".into(),
        ));
    }
    if find_run(pool, user_id, plan_id, &input.author_run_id)
        .await?
        .is_none()
    {
        return Err(AppError::NotFound("Agent run".into()));
    }

    let existing_sql = format!(
        "SELECT {ENTRY_COLUMNS} FROM coordination_entry WHERE author_run_id = $1 AND client_mutation_id = $2"
    );
    if let Some(existing) = sqlx::query_as::<_, CoordinationEntry>(&existing_sql)
        .bind(&input.author_run_id)
        .bind(&input.client_mutation_id)
        .fetch_optional(pool)
        .await?
    {
        return if same_entry(&existing, &input) {
            Ok(existing)
        } else {
            Err(AppError::Conflict(
                "clientMutationId was reused with different entry content".into(),
            ))
        };
    }

    let id = crate::new_id();
    let insert = format!(
        "INSERT INTO coordination_entry (id, plan_id, task_id, author_run_id, recipient_run_id, reply_to_id, kind, body, metadata, client_mutation_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING {ENTRY_COLUMNS}"
    );
    match sqlx::query_as::<_, CoordinationEntry>(&insert)
        .bind(id)
        .bind(plan_id)
        .bind(&input.task_id)
        .bind(&input.author_run_id)
        .bind(&input.recipient_run_id)
        .bind(&input.reply_to_id)
        .bind(&input.kind)
        .bind(input.body.trim())
        .bind(Json(input.metadata.clone()))
        .bind(&input.client_mutation_id)
        .fetch_one(pool)
        .await
    {
        Ok(row) => {
            touch_run(pool, plan_id, &input.author_run_id).await;
            board_events::notify(pool, plan_id).await;
            Ok(row)
        }
        Err(sqlx::Error::Database(e)) if e.is_foreign_key_violation() => {
            Err(AppError::NotFound("Coordination entry reference".into()))
        }
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            let existing = sqlx::query_as::<_, CoordinationEntry>(&existing_sql)
                .bind(&input.author_run_id)
                .bind(&input.client_mutation_id)
                .fetch_one(pool)
                .await?;
            if same_entry(&existing, &input) {
                Ok(existing)
            } else {
                Err(AppError::Conflict(
                    "clientMutationId was reused with different entry content".into(),
                ))
            }
        }
        Err(e) => Err(e.into()),
    }
}

pub async fn list_entries_after(
    pool: &PgPool,
    user_id: &str,
    plan_id: &str,
    run_id: Option<&str>,
    after_sequence: i64,
    limit: i64,
) -> AppResult<Vec<CoordinationEntry>> {
    own_plan(pool, user_id, plan_id).await?;
    if after_sequence < 0 {
        return Err(AppError::Validation(
            "afterSequence cannot be negative".into(),
        ));
    }
    if let Some(run) = run_id
        && find_run(pool, user_id, plan_id, run).await?.is_none()
    {
        return Err(AppError::NotFound("Agent run".into()));
    }
    let sql = format!(
        "SELECT {ENTRY_COLUMNS} FROM coordination_entry WHERE plan_id = $1 AND sequence > $2 AND ($3::text IS NULL OR recipient_run_id IS NULL OR author_run_id = $3 OR recipient_run_id = $3) ORDER BY sequence ASC LIMIT $4"
    );
    Ok(sqlx::query_as::<_, CoordinationEntry>(&sql)
        .bind(plan_id)
        .bind(after_sequence)
        .bind(run_id)
        .bind(limit)
        .fetch_all(pool)
        .await?)
}

pub async fn max_sequence(pool: &PgPool, user_id: &str, plan_id: &str) -> AppResult<i64> {
    own_plan(pool, user_id, plan_id).await?;
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(sequence), 0) FROM coordination_entry WHERE plan_id = $1",
    )
    .bind(plan_id)
    .fetch_one(pool)
    .await?)
}
