//! Board statistics and escalations.

use super::*;

#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ProfileStats {
    pub profile: String,
    pub runs: i64,
    pub finished: i64,
    pub abandoned: i64,
    pub avg_tokens: Option<f64>,
    pub approved: i64,
    pub changes_requested: i64,
}

/// Per-profile run counts, mean tokens (in + out, over runs that reported
/// them) and review verdicts across the user's plans. A run's profile is its
/// recorded outcome profile, else its first capability.
pub async fn profile_stats(pool: &PgPool, user_id: &str) -> AppResult<Vec<ProfileStats>> {
    Ok(sqlx::query_as::<_, ProfileStats>(
        r#"WITH run_stats AS (
               SELECT COALESCE(r.metadata->'outcome'->>'profile', r.capabilities->>0) AS profile,
                      count(*) AS runs,
                      count(*) FILTER (WHERE r.status = 'finished') AS finished,
                      count(*) FILTER (WHERE r.status = 'abandoned') AS abandoned,
                      (avg(COALESCE((r.metadata->'outcome'->>'tokensIn')::bigint, 0)
                          + COALESCE((r.metadata->'outcome'->>'tokensOut')::bigint, 0))
                          FILTER (WHERE jsonb_typeof(r.metadata->'outcome'->'tokensIn') = 'number' OR jsonb_typeof(r.metadata->'outcome'->'tokensOut') = 'number'))::float8 AS avg_tokens
               FROM agent_run r JOIN plan p ON p.id = r.plan_id
               WHERE p.user_id = $1
                 AND COALESCE(r.metadata->'outcome'->>'profile', r.capabilities->>0) NOT IN ('orchestrate', 'review')
               GROUP BY 1
           ), verdicts AS (
               SELECT e.metadata->>'profile' AS profile,
                      count(*) FILTER (WHERE e.metadata->>'verdict' = 'approved') AS approved,
                      count(*) FILTER (WHERE e.metadata->>'verdict' = 'changes_requested') AS changes_requested
               FROM coordination_entry e JOIN plan p ON p.id = e.plan_id
               WHERE p.user_id = $1 AND e.kind = 'decision'
                 AND e.metadata->>'operation' = 'task_review'
               GROUP BY 1
           )
           SELECT COALESCE(rs.profile, v.profile) AS profile,
                  COALESCE(rs.runs, 0) AS runs,
                  COALESCE(rs.finished, 0) AS finished,
                  COALESCE(rs.abandoned, 0) AS abandoned,
                  rs.avg_tokens,
                  COALESCE(v.approved, 0) AS approved,
                  COALESCE(v.changes_requested, 0) AS changes_requested
           FROM run_stats rs FULL OUTER JOIN verdicts v ON v.profile = rs.profile
           WHERE COALESCE(rs.profile, v.profile) IS NOT NULL
           ORDER BY 1"#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?)
}

/// A directed question with no answer escalates to the human after this long.
pub const ESCALATE_AFTER_SECONDS: i64 = 15 * 60;

#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Escalation {
    pub plan_id: String,
    pub plan_title: String,
    pub entry: CoordinationEntry,
    pub age_seconds: i64,
}

#[derive(sqlx::FromRow)]
pub(super) struct EscalationRow {
    plan_title: String,
    age_seconds: i64,
    #[sqlx(flatten)]
    entry: CoordinationEntry,
}

/// Unanswered `question` entries across the user's plans that need a human:
/// flagged with `metadata.escalate`, addressed to an abandoned run, or
/// addressed to a run and older than [`ESCALATE_AFTER_SECONDS`]. Oldest first.
pub async fn list_escalations(pool: &PgPool, user_id: &str) -> AppResult<Vec<Escalation>> {
    let rows = sqlx::query_as::<_, EscalationRow>(
        r#"SELECT p.title AS plan_title,
                  EXTRACT(EPOCH FROM (now() - q.created_at))::bigint AS age_seconds,
                  q.id, q.sequence, q.plan_id, q.task_id, q.author_run_id, q.recipient_run_id,
                  q.reply_to_id, q.kind, q.body, q.metadata, q.client_mutation_id, q.created_at
           FROM coordination_entry q
           JOIN plan p ON p.id = q.plan_id
           LEFT JOIN agent_run rr ON rr.id = q.recipient_run_id
           WHERE p.user_id = $1 AND q.kind = 'question'
             AND p.status NOT IN ('completed', 'archived')
             AND NOT EXISTS (SELECT 1 FROM coordination_entry a
                              WHERE a.reply_to_id = q.id AND a.kind = 'answer')
             AND (q.metadata->>'escalate' = 'true'
                  OR rr.status = 'abandoned'
                  OR (q.recipient_run_id IS NOT NULL
                      AND q.created_at < now() - make_interval(secs => $2::double precision)))
           ORDER BY q.created_at ASC, q.sequence ASC"#,
    )
    .bind(user_id)
    .bind(ESCALATE_AFTER_SECONDS as f64)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Escalation {
            plan_id: row.entry.plan_id.clone(),
            plan_title: row.plan_title,
            entry: row.entry,
            age_seconds: row.age_seconds.max(0),
        })
        .collect())
}
