//! Notifications are hints only. Each listener rechecks durable pts on timeout.
//! A fixed set of buckets bounds memory even as accounts come and go.
use sqlx::{PgPool, postgres::PgListener};
use std::{sync::Arc, time::Duration};
use tokio::sync::broadcast::{self, Sender};

#[derive(Clone)]
pub struct Hints(Arc<Vec<Sender<i64>>>);
impl Hints {
    pub async fn start(pool: &PgPool) -> Result<Self, sqlx::Error> {
        let mut listener = PgListener::connect_with(pool).await?;
        listener.listen("tg_inbox").await?;
        let hints = Self(Arc::new(
            (0..1024).map(|_| broadcast::channel(32).0).collect(),
        ));
        let tx = hints.clone();
        tokio::spawn(async move {
            loop {
                match listener.recv().await {
                    Ok(note) => {
                        if let Ok(id) = note.payload().parse::<i64>() {
                            let _ = tx.bucket(id).send(id);
                        }
                    }
                    Err(sqlx::Error::PoolClosed) => break,
                    Err(_) => {
                        tracing::warn!("inbox listener reconnecting");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        });
        Ok(hints)
    }
    pub(crate) fn bucket(&self, id: i64) -> &Sender<i64> {
        &self.0[id as usize % self.0.len()]
    }
    pub async fn wait(&self, pool: &PgPool, owner: i64, pts: i32) -> Result<(), sqlx::Error> {
        // Subscribe first to close the race between reading the cursor and waiting.
        let mut rx = self.bucket(owner).subscribe();
        let current: i32 = sqlx::query_scalar("SELECT pts FROM accounts WHERE id=$1")
            .bind(owner)
            .fetch_one(pool)
            .await?;
        if current == pts {
            let _ = tokio::time::timeout(Duration::from_secs(7), async {
                while let Ok(id) = rx.recv().await {
                    if id == owner {
                        break;
                    }
                }
            })
            .await;
        }
        Ok(())
    }
}
