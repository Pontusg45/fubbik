//! Marks silent agent runs `abandoned` so the board does not list ghosts.

use std::time::Duration;

use sqlx::PgPool;

use crate::background::BackgroundRuntime;

/// A run with no heartbeat (claim, renew, entry, ack, rejoin) for this long
/// and no live claim is considered gone.
pub const STALE_AFTER: Duration = Duration::from_secs(30 * 60);
const SCAN_INTERVAL: Duration = Duration::from_secs(5 * 60);

pub async fn run_once(pool: &PgPool, stale_after: Duration) {
    match fubbik_db::repo::coordination::reap_stale_runs(pool, stale_after).await {
        Ok(reaped) if !reaped.is_empty() => {
            tracing::info!(count = reaped.len(), "marked silent agent runs abandoned");
        }
        Ok(_) => {}
        Err(err) => tracing::warn!(error = %err, "stale agent run reaper failed"),
    }
}

/// Starts the periodic reaper. Callers gate this on the `coordination` switch.
pub fn spawn(pool: PgPool, background: BackgroundRuntime) {
    let cancellation = background.cancellation_token();
    background.spawn(async move {
        loop {
            tokio::select! {
                _ = cancellation.cancelled() => return,
                _ = tokio::time::sleep(SCAN_INTERVAL) => {}
            }
            run_once(&pool, STALE_AFTER).await;
        }
    });
}
