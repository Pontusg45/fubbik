//! Wake-ups for long-polling board readers.
//!
//! Every board mutation (entry insert, claim change, task transition) calls
//! `pg_notify('board_events', <plan_id>)` in its own transaction. A single
//! `PgListener` per database (shared by every waiting request, not one
//! connection per request) fans those notifications out over a broadcast
//! channel. The listener only lives while at least one request is waiting,
//! so an idle process holds no extra connection.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use sqlx::postgres::PgListener;
use sqlx::{PgPool, Postgres, Transaction};
use tokio::sync::{Notify, broadcast};

pub const CHANNEL: &str = "board_events";

/// Safety net for notifications lost while the listener reconnects.
const RECHECK_INTERVAL: Duration = Duration::from_secs(10);

/// Sends a wake-up for `plan_id` when `tx` commits.
pub async fn notify_in_tx(tx: &mut Transaction<'_, Postgres>, plan_id: &str) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_notify($1, $2)")
        .bind(CHANNEL)
        .bind(plan_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Sends a wake-up for `plan_id` immediately (best effort: a failure only
/// delays long-polling readers until their timeout).
pub async fn notify(pool: &PgPool, plan_id: &str) {
    let _ = sqlx::query("SELECT pg_notify($1, $2)")
        .bind(CHANNEL)
        .bind(plan_id)
        .execute(pool)
        .await;
}

struct Hub {
    tx: broadcast::Sender<String>,
    waiters: AtomicUsize,
    idle: Notify,
}

type Registry = Mutex<HashMap<String, Arc<Hub>>>;

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

fn pool_key(pool: &PgPool) -> String {
    let o = pool.connect_options();
    format!(
        "{}:{}/{}",
        o.get_host(),
        o.get_port(),
        o.get_database().unwrap_or_default()
    )
}

/// One waiting request. Dropping it releases its share of the listener.
pub struct Subscription {
    hub: Arc<Hub>,
    rx: broadcast::Receiver<String>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if self.hub.waiters.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.hub.idle.notify_one();
        }
    }
}

impl Subscription {
    /// Waits until a change for `plan_id` is announced, the periodic recheck
    /// fires (`true` means "worth re-reading"), or `deadline` passes (`false`).
    pub async fn wait(&mut self, plan_id: &str, deadline: tokio::time::Instant) -> bool {
        loop {
            let recheck = (tokio::time::Instant::now() + RECHECK_INTERVAL).min(deadline);
            let outcome = tokio::time::timeout_at(recheck, self.rx.recv()).await;
            match outcome {
                Ok(Ok(id)) if id.is_empty() || id == plan_id => return true,
                Ok(Ok(_)) => continue,
                // Missed messages: something may have changed.
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => return true,
                Ok(Err(broadcast::error::RecvError::Closed)) => return true,
                Err(_) => return tokio::time::Instant::now() < deadline,
            }
        }
    }
}

/// Subscribes to board changes. Subscribe *before* reading the board so a
/// change between the read and the wait is not missed.
pub fn subscribe(pool: &PgPool) -> Subscription {
    let key = pool_key(pool);
    let mut map = registry().lock().expect("board hub registry poisoned");
    let hub = match map.get(&key) {
        Some(hub) => hub.clone(),
        None => {
            let (tx, _) = broadcast::channel(256);
            let hub = Arc::new(Hub {
                tx,
                waiters: AtomicUsize::new(0),
                idle: Notify::new(),
            });
            map.insert(key.clone(), hub.clone());
            tokio::spawn(run_hub(pool.clone(), key.clone(), hub.clone()));
            hub
        }
    };
    hub.waiters.fetch_add(1, Ordering::SeqCst);
    let rx = hub.tx.subscribe();
    Subscription { hub, rx }
}

async fn run_hub(pool: PgPool, key: String, hub: Arc<Hub>) {
    let mut listener: Option<PgListener> = None;
    loop {
        if listener.is_none() {
            if let Ok(mut l) = PgListener::connect_with(&pool).await
                && l.listen(CHANNEL).await.is_ok()
            {
                listener = Some(l);
            } else {
                // Retry shortly; waiters fall back to their periodic recheck.
                tokio::select! {
                    _ = hub.idle.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
            }
        }
        if try_retire(&key, &hub) {
            return;
        }
        let Some(l) = listener.as_mut() else { continue };
        tokio::select! {
            _ = hub.idle.notified() => {
                if try_retire(&key, &hub) {
                    return;
                }
            }
            msg = l.recv() => match msg {
                Ok(n) => { let _ = hub.tx.send(n.payload().to_string()); }
                Err(_) => {
                    // The connection dropped; wake waiters so they re-read,
                    // then reconnect.
                    let _ = hub.tx.send(String::new());
                    listener = None;
                }
            }
        }
    }
}

/// Removes the hub when nobody is waiting. Checked under the registry lock so
/// a concurrent `subscribe` either sees the live hub or creates a new one.
fn try_retire(key: &str, hub: &Arc<Hub>) -> bool {
    let mut map = registry().lock().expect("board hub registry poisoned");
    if hub.waiters.load(Ordering::SeqCst) == 0 {
        if map.get(key).is_some_and(|h| Arc::ptr_eq(h, hub)) {
            map.remove(key);
        }
        return true;
    }
    false
}
