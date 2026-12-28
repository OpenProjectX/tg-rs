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
    response["schema_version"] = json!(1);
    response["profile"] = json!(if community { "community" } else { "enterprise" });
    response["protocol"] =
        json!({"layers":[229,233,237],"mtproto":"2.0","extension":1,"enrolled_tcp_port":tcp});
    response["capabilities"] = json!({"directory":!community,"contacts":community,"workspaces":!community,"threads":!community,"ntfy":app.ntfy.is_some()});
    Ok(Json(response))
}

pub async fn invite(db: &sqlx::PgPool, handle: &str) -> anyhow::Result<()> {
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
