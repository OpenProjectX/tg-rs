//! Durable, coalesced FCM wake-ups. Each claim has a short lease, no connection
//! is held during HTTP, and a response cannot acknowledge a newer message.
use gcp_auth::{CustomServiceAccount, TokenProvider};
use serde_json::json;
use sqlx::PgPool;
use std::{env, time::Duration};

struct Sender {
    db: PgPool,
    auth: CustomServiceAccount,
    http: reqwest::Client,
    endpoint: String,
}

pub fn start(db: PgPool) -> anyhow::Result<()> {
    let Some(path) = env::var_os("TG_FCM_CREDENTIALS") else {
        return Ok(());
    };
    let project = env::var("TG_FCM_PROJECT")?;
    anyhow::ensure!(
        !project.is_empty()
            && project
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    );
    let sender = std::sync::Arc::new(Sender {
        db,
        auth: CustomServiceAccount::from_file(path)?,
        http: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()?,
        endpoint: format!("https://fcm.googleapis.com/v1/projects/{project}/messages:send"),
    });
    for _ in 0..4 {
        let worker = sender.clone();
        tokio::spawn(async move {
            loop {
                match worker.once().await {
                    Ok(true) => continue,
                    Ok(false) => tokio::time::sleep(Duration::from_secs(2)).await,
                    Err(_) => {
                        tracing::warn!("push worker deferred");
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
            }
        });
    }
    Ok(())
}

impl Sender {
    async fn once(&self) -> anyhow::Result<bool> {
        let row:Option<(i64,String,i32,i32)>=sqlx::query_as(
            "WITH claim AS (
              SELECT p.device FROM push_devices p JOIN devices d ON d.key_id=p.device
              JOIN accounts a ON a.id=d.owner_id
              WHERE p.due<=now() AND a.enabled AND a.directory_active AND d.generation=a.generation
              AND d.expires_at>now() ORDER BY p.due LIMIT 1 FOR UPDATE OF p SKIP LOCKED)
             UPDATE push_devices p SET attempts=attempts+1,
                due=now()+make_interval(secs=>least(900,30*(1<<least(5,attempts))))
             FROM claim WHERE p.device=claim.device RETURNING p.device,p.token,p.pending,p.attempts")
            .fetch_optional(&self.db).await?;
        let Some((id, token, pts, attempts)) = row else {
            return Ok(false);
        };
        let result = tokio::time::timeout(Duration::from_secs(18), self.send(&token)).await;
        let query = match result {
            Ok(Ok(200)) => "UPDATE push_devices SET pending=NULL,due=NULL,attempts=0",
            Ok(Ok(404)) => "DELETE FROM push_devices",
            _ if attempts >= 10 => {
                tracing::warn!("push retries exhausted");
                "UPDATE push_devices SET pending=NULL,due=NULL,attempts=0"
            }
            _ => {
                tracing::warn!("push delivery deferred");
                return Ok(true);
            }
        };
        sqlx::query(&format!(
            "{query} WHERE device=$1 AND pending=$2 AND token=$3"
        ))
        .bind(id)
        .bind(pts)
        .bind(token)
        .execute(&self.db)
        .await?;
        Ok(true)
    }

    async fn send(&self, device: &str) -> anyhow::Result<u16> {
        let auth = self
            .auth
            .token(&["https://www.googleapis.com/auth/firebase.messaging"])
            .await?;
        let response = self
            .http
            .post(&self.endpoint)
            .bearer_auth(auth.as_str())
            .json(&json!({
                "message":{"token":device,"data":{"work":"sync"},"android":{
                    "priority":"high","ttl":"3600s","collapse_key":"work"
                }}
            }))
            .send()
            .await?;
        let status = response.status().as_u16();
        if status == 404 {
            let body: serde_json::Value = response.json().await?;
            if body
                .pointer("/error/details/0/errorCode")
                .and_then(|v| v.as_str())
                != Some("UNREGISTERED")
            {
                anyhow::bail!("FCM project unavailable");
            }
        }
        Ok(status)
    }
}
