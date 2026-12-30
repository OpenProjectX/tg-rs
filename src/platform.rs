//! One security domain per database. No remote endpoint overrides in discovery.
use crate::{Error, Shared, auth, now, workspace};
use axum::{Json, extract::State, http::HeaderMap};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::env;

pub const COMMUNITY: &str = "opx:community";
#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    All,
    Api,
    Worker,
}
pub fn config() -> anyhow::Result<(bool, Role)> {
    let community = match env::var("TG_PROFILE").as_deref() {
        Ok("community") => true,
        Ok("enterprise") | Err(env::VarError::NotPresent) => false,
        _ => anyhow::bail!("invalid TG_PROFILE"),
    };
    let role = match env::var("TG_ROLE").as_deref() {
        Ok("all") | Err(env::VarError::NotPresent) => Role::All,
        Ok("api") => Role::Api,
        Ok("worker") => Role::Worker,
        _ => anyhow::bail!("invalid TG_ROLE"),
    };
    Ok((community, role))
}

pub async fn discovery(State(app): State<Shared>) -> Result<Json<Value>, Error> {
    let community = matches!(app.idp, auth::Backend::Community);
    let tcp = app.tcp_port;
    let mut response = workspace::discovery(State(app.clone())).await?.0;
    response["email_code"] = json!(app.delivery.mail.is_some());
    response["phone_code"] = json!(app.delivery.sms.is_some());
    response["schema_version"] = json!(1);
    response["profile"] = json!(if community { "community" } else { "enterprise" });
    response["protocol"] =
        json!({"layers":[229,233,237],"mtproto":"2.0","extension":1,"enrolled_tcp_port":tcp});
    response["capabilities"] = json!({"bots":true,"directory":!community,"contacts":community,"workspaces":!community,"threads":!community,"ntfy":app.ntfy.is_some()});
    Ok(Json(response))
}

pub async fn invite(db: &sqlx::PgPool, handle: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !handle.to_ascii_lowercase().starts_with("member_")
            && !handle.to_ascii_lowercase().ends_with("bot"),
        "reserved member_ prefix or bot suffix"
    );
    let token = hex::encode(rand::random::<[u8; 24]>());
    sqlx::query("INSERT INTO community_keys(handle,digest) VALUES($1,$2)")
        .bind(handle)
        .bind(Sha256::digest(token.as_bytes()).as_slice())
        .execute(db)
        .await?;
    println!("{token}");
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Login {
    username: String,
    password: String,
}
pub async fn login(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> Result<Json<auth::Device>, Error> {
    if !matches!(app.idp, auth::Backend::Community) || input.password.len() != 48 {
        return Err(Error::Denied);
    }
    let _permit = app.slots.try_acquire().map_err(|_| Error::Busy)?;
    let name: String = sqlx::query_scalar(
        "SELECT handle FROM community_keys WHERE handle=lower($1) AND digest=$2",
    )
    .bind(input.username)
    .bind(Sha256::digest(input.password.as_bytes()).as_slice())
    .fetch_optional(&app.db)
    .await?
    .ok_or(Error::Denied)?;
    Ok(Json(
        auth::issue(
            &app.db,
            &app.secret,
            COMMUNITY,
            &name,
            &name,
            now() + 90 * 86400,
            auth::layer(&headers)?,
        )
        .await?,
    ))
}

/// Operator-only commands. The runtime role intentionally lacks policy write access.
/// A policy change and its audit record share one transaction.
pub async fn administer(db: &sqlx::PgPool, args: &[String]) -> anyhow::Result<bool> {
    match args {
        [cmd, id] if cmd == "sessions" => {
            let owner: i64 = id.parse()?;
            let rows:Vec<(String,i64,String)>=sqlx::query_as(
                "SELECT md5(d.key_id::text),extract(epoch FROM expires_at)::bigint,coalesce(provider,'none')
                 FROM devices d LEFT JOIN push_devices p ON p.device=d.key_id WHERE owner_id=$1
                 AND expires_at>now() ORDER BY expires_at").bind(owner).fetch_all(db).await?;
            for (device, expiry, provider) in rows {
                println!("{device}\t{expiry}\t{provider}");
            }
        }
        [cmd, id, value] if cmd == "revoke-session" || cmd == "group-policy" => {
            let owner: i64 = id.parse()?;
            let mut tx = db.begin().await?;
            let action = if cmd == "revoke-session" {
                let changed =
                    sqlx::query("DELETE FROM devices WHERE owner_id=$1 AND md5(key_id::text)=$2")
                        .bind(owner)
                        .bind(value)
                        .execute(&mut *tx)
                        .await?
                        .rows_affected();
                anyhow::ensure!(changed == 1, "unknown session");
                "admin_revoke_session"
            } else {
                anyhow::ensure!(
                    matches!(value.as_str(), "allow" | "deny"),
                    "expected allow or deny"
                );
                let changed=sqlx::query("INSERT INTO organization_policy(issuer,allow_group_creation)
                    SELECT issuer,$2 FROM accounts WHERE id=$1 AND issuer<>$3
                    ON CONFLICT(issuer) DO UPDATE SET allow_group_creation=excluded.allow_group_creation")
                    .bind(owner).bind(value=="allow").bind(COMMUNITY).execute(&mut *tx).await?.rows_affected();
                anyhow::ensure!(changed == 1, "expected an organization member");
                if value == "allow" {
                    "admin_allow_groups"
                } else {
                    "admin_deny_groups"
                }
            };
            sqlx::query("INSERT INTO audit(account_id,action) VALUES($1,$2)")
                .bind(owner)
                .bind(action)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}
