use super::*;
use std::time::Duration;

// Only the head of each bot's queue may be leased. Never hold a connection
// while waiting for a remote server. A crashed worker's lease expires.
async fn deliver(db: &PgPool, client: &reqwest::Client, issuer: &str) -> Result<bool> {
    let row:Option<(i64,i64,Value,String,String,i32)>=sqlx::query_as(
      "WITH candidate AS (
       SELECT q.bot,q.id,b.webhook,b.hook_secret FROM bots b JOIN accounts a ON a.id=b.owner_id
       JOIN accounts s ON s.id=b.id JOIN bot_destinations d ON d.bot=b.id AND d.url=b.webhook
       JOIN bot_queue q ON q.bot=b.id AND q.id=(SELECT min(id) FROM eligible_updates WHERE bot=b.id)
       WHERE s.issuer=$1 AND a.issuer=$1 AND b.active AND s.enabled AND a.enabled AND a.directory_active AND b.webhook<>'' AND q.due<=now()
       AND q.created>now()-interval '24 hours' ORDER BY q.due LIMIT 1 FOR UPDATE OF q SKIP LOCKED)
       UPDATE bot_queue q SET due=now()+interval '30 seconds',attempts=attempts+1 FROM candidate c
       WHERE q.bot=c.bot AND q.id=c.id RETURNING q.bot,q.id,q.payload,c.webhook,c.hook_secret,q.attempts")
       .bind(issuer).fetch_optional(db).await?;
    let Some((bot, id, payload, url, secret, attempt)) = row else {
        return Ok(false);
    };
    let mut req = client.post(&url).json(&payload);
    if !secret.is_empty() {
        req = req.header("X-Telegram-Bot-Api-Secret-Token", secret)
    }
    let ok = req.send().await.is_ok_and(|r| r.status().is_success());
    crate::metrics::webhook(ok);
    if ok {
        sqlx::query("DELETE FROM bot_queue q USING bots b WHERE q.bot=$1 AND q.id=$2 AND q.attempts=$3 AND b.id=q.bot AND b.webhook=$4")
          .bind(bot).bind(id).bind(attempt).bind(url).execute(db).await?;
    } else {
        sqlx::query("WITH failed AS (UPDATE bots SET last_error=$4 WHERE id=$1 AND webhook=$5 RETURNING id)
          UPDATE bot_queue SET due=now()+make_interval(secs=>least(900,power(2,least(attempts,10)))) WHERE bot IN (SELECT id FROM failed) AND id=$2 AND attempts=$3")
          .bind(bot).bind(id).bind(attempt).bind(now()).bind(url).execute(db).await?;
    }
    Ok(true)
}
pub fn worker(db: PgPool, issuer: &str) {
    let cleanup = db.clone();
    tokio::spawn(async move {
        let db = cleanup;
        let mut clock = tokio::time::interval(Duration::from_secs(60));
        while !db.is_closed() {
            clock.tick().await;
            for sql in [
                "DELETE FROM bot_queue WHERE created<now()-interval '24 hours'",
                "DELETE FROM bot_callbacks WHERE created<now()-interval '5 minutes'",
            ] {
                if sqlx::query(sql).execute(&db).await.is_err() {
                    tracing::warn!("bot expiry failed")
                }
            }
        }
    });
    for _ in 0..2 {
        let db = db.clone();
        let issuer = issuer.to_owned();
        tokio::spawn(async move {
            let client = reqwest::Client::builder()
                .no_proxy()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(8))
                .build()
                .expect("webhook TLS");
            while !db.is_closed() {
                match deliver(&db, &client, &issuer).await {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(_) => tracing::warn!("bot delivery unavailable"),
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
    }
}

async fn filters(db: &mut PgConnection, bot: i64, v: &Value) -> Result<()> {
    if let Some(list) = v.get("allowed_updates") {
        let entries: Vec<String> = serde_json::from_value(list.clone()).map_err(|_| Error::Bad)?;
        if entries.len() > 128 || entries.iter().any(|s| s.len() > 96) {
            return Err(Error::Bad);
        }
        sqlx::query("UPDATE bots SET allowed_updates=$2 WHERE id=$1 AND allowed_updates<>$2")
            .bind(bot)
            .bind(entries)
            .execute(db)
            .await?;
    }
    Ok(())
}

pub async fn configure(db: &mut PgConnection, bot: i64, v: &Value, delete: bool) -> Result<Value> {
    filters(db, bot, v).await?;
    let url = if delete {
        ""
    } else {
        v["url"].as_str().ok_or(Error::Bad)?
    };
    let secret = if url.is_empty() {
        ""
    } else {
        v["secret_token"].as_str().unwrap_or_default()
    };
    if !url.is_empty() {
        let u = reqwest::Url::parse(url).map_err(|_| Error::Bad)?;
        if url.len() > 2048
            || u.scheme() != "https"
            || !u.username().is_empty()
            || u.password().is_some()
            || u.fragment().is_some()
            || secret.len() > 256
            || !secret
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(Error::Bad);
        }
        sqlx::query("SELECT FROM bot_destinations WHERE bot=$1 AND url=$2")
            .bind(bot)
            .bind(url)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::Denied)?;
    }
    sqlx::query("UPDATE bots SET webhook=$2,hook_secret=$3,last_error=NULL WHERE id=$1")
        .bind(bot)
        .bind(url)
        .bind(secret)
        .execute(&mut *db)
        .await?;
    if matches!(v["drop_pending_updates"].as_str(), Some("true" | "1"))
        || v["drop_pending_updates"] == true
    {
        sqlx::query("DELETE FROM bot_queue WHERE bot=$1")
            .bind(bot)
            .execute(&mut *db)
            .await?;
    }
    wake(db, bot).await?;
    apps::audit(
        db,
        bot,
        bot,
        None,
        if url.is_empty() {
            "deleteWebhook"
        } else {
            "setWebhook"
        },
    )
    .await?;
    Ok(json!(true))
}

pub async fn poll(app: &Shared, digest: &[u8], v: &Value) -> Result<Value> {
    let _permit = app.waiting.try_acquire().map_err(|_| Error::Limit)?;
    let limit = http::optional(v, "limit", 100)?;
    let timeout = http::optional(v, "timeout", 0)?;
    if !(1..=100).contains(&limit) || timeout < 0 {
        return Err(Error::Bad);
    }
    let mut first = true;
    let mut offset = http::optional(v, "offset", 0)?;
    let end = tokio::time::Instant::now() + Duration::from_secs(timeout.min(50) as u64);
    loop {
        let mut tx = app.db.begin().await?;
        let (bot, hook) = http::identity(&mut tx, digest, app.idp.issuer()).await?;
        // Subscribe before reading the durable queue. Keep no DB connection
        // while waiting and recheck periodically after listener reconnects.
        let mut rx = app.hints.bucket(bot).subscribe();
        if !hook.is_empty() {
            return Err(Error::Rpc(
                409,
                "Conflict: can't use getUpdates while webhook is active",
            ));
        }
        if first {
            let current: String = sqlx::query_scalar(
                "SELECT webhook FROM bots WHERE id=$1 AND digest=$2 AND active FOR UPDATE",
            )
            .bind(bot)
            .bind(digest)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Rpc(401, "Unauthorized"))?;
            if !current.is_empty() {
                return Err(Error::Rpc(409, "Conflict: webhook active"));
            }
            filters(&mut tx, bot, v).await?;
            first = false;
        }
        if offset < 0 {
            offset=sqlx::query_scalar("SELECT coalesce((SELECT id FROM eligible_updates WHERE bot=$1 ORDER BY id DESC OFFSET $2 LIMIT 1),0)")
            .bind(bot).bind(offset.checked_neg().ok_or(Error::Bad)?-1).fetch_one(&mut *tx).await?;
        }
        if offset > 0 {
            sqlx::query("DELETE FROM bot_queue WHERE bot=$1 AND id<$2")
                .bind(bot)
                .bind(offset)
                .execute(&mut *tx)
                .await?;
            offset = 0;
        }
        let items:Vec<Value>=sqlx::query_scalar("SELECT payload FROM eligible_updates WHERE bot=$1 AND created>now()-interval '24 hours' ORDER BY id LIMIT $2")
        .bind(bot).bind(limit).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        if !items.is_empty() || tokio::time::Instant::now() >= end {
            return Ok(Value::Array(items));
        }
        let deadline = end.min(tokio::time::Instant::now() + Duration::from_secs(5));
        let _ = tokio::time::timeout_at(deadline, async {
            while let Ok(id) = rx.recv().await {
                if id == bot {
                    break;
                }
            }
        })
        .await;
    }
}
