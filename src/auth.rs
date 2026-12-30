use crate::{Error, Shared, now};
use axum::{Json, extract::State, http::HeaderMap};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use sqlx::PgPool;
use std::{env, time::Duration};

pub enum Backend {
    Local,
    Community,
    Oidc(Box<Provider>),
    Ldap(crate::directory::Directory),
}
impl Backend {
    pub fn issuer(&self) -> &str {
        match self {
            Self::Local => "local",
            Self::Community => crate::platform::COMMUNITY,
            Self::Oidc(p) => &p.issuer,
            Self::Ldap(p) => &p.issuer,
        }
    }
}
pub fn layer(headers: &HeaderMap) -> Result<i32, Error> {
    match headers.get("x-tg-layer").map(|h| h.as_bytes()) {
        Some(b"233") => Ok(233),
        Some(b"237") => Ok(237),
        Some(b"229") | None => Ok(229),
        _ => Err(Error::Bad),
    }
}
pub struct Provider {
    client: reqwest::Client,
    endpoint: reqwest::Url,
    pub issuer: String,
    client_id: String,
    client_secret: String,
    audience: String,
}
impl Provider {
    pub fn load() -> anyhow::Result<Self> {
        let endpoint = reqwest::Url::parse(&env::var("TG_INTROSPECTION_URL")?)?;
        let issuer = env::var("TG_ISSUER")?;
        let audience = env::var("TG_AUDIENCE")?;
        let client_id = env::var("TG_CLIENT_ID")?;
        let client_secret = env::var("TG_CLIENT_SECRET")?;
        anyhow::ensure!(
            endpoint.scheme() == "https" && reqwest::Url::parse(&issuer)?.scheme() == "https",
            "HTTPS required"
        );
        anyhow::ensure!(
            [&audience, &client_id, &client_secret]
                .iter()
                .all(|s| !s.trim().is_empty()),
            "empty identity setting"
        );
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            client,
            endpoint,
            issuer,
            client_id,
            client_secret,
            audience,
        })
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Claims {
    active: bool,
    iss: String,
    sub: String,
    exp: i64,
    aud: serde_json::Value,
    scope: String,
    preferred_username: Option<String>,
}
impl Claims {
    fn allowed(&self, issuer: &str, audience: &str) -> bool {
        self.active
            && self.iss == issuer
            && !self.sub.is_empty()
            && self.exp > now()
            && self.scope.split_ascii_whitespace().any(|s| s == "tg.chat")
            && (self.aud == audience
                || self
                    .aud
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == audience)))
    }
}

pub async fn login(State(app): State<Shared>, headers: HeaderMap) -> Result<Json<Device>, Error> {
    let _permit = app.slots.try_acquire().map_err(|_| {
        tracing::warn!("identity provider request failed");
        Error::Busy
    })?;
    let Backend::Oidc(p) = &app.idp else {
        return Err(Error::Denied);
    };
    let token = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|s| !s.is_empty() && s.len() <= 8192)
        .ok_or(Error::Denied)?;
    let layer = layer(&headers)?;
    let res = p
        .client
        .post(p.endpoint.clone())
        .basic_auth(&p.client_id, Some(&p.client_secret))
        .form(&[("token", token), ("token_type_hint", "access_token")])
        .send()
        .await
        .map_err(|_| {
            tracing::warn!("identity provider request failed");
            Error::Busy
        })?;
    if !res.status().is_success() {
        return Err(Error::Busy);
    }
    let c: Claims = res.json().await.map_err(|_| {
        tracing::warn!("identity provider request failed");
        Error::Busy
    })?;
    if !c.allowed(&p.issuer, &p.audience) {
        return Err(Error::Denied);
    }
    Ok(Json(
        issue(
            &app.db,
            &app.secret,
            &p.issuer,
            &c.sub,
            c.preferred_username.as_deref().unwrap_or(&c.sub),
            c.exp.min(now() + 900),
            layer,
        )
        .await?,
    ))
}

// Only the nonce lives in PostgreSQL. All replicas share the same external root key.
pub fn derive(secret: &[u8; 32], nonce: &[u8]) -> [u8; 256] {
    use ring::hkdf::{HKDF_SHA256, KeyType, Salt};
    struct Size;
    impl KeyType for Size {
        fn len(&self) -> usize {
            256
        }
    }
    let mut key = [0; 256];
    Salt::new(HKDF_SHA256, nonce)
        .extract(secret)
        .expand(&[b"tg-rs/mtproto/device/v1"], Size)
        .unwrap()
        .fill(&mut key)
        .unwrap();
    key
}

#[derive(Serialize)]
pub struct Device {
    display_name: String,
    user_id: i64,
    auth_key: String,
    api_token: String,
    salt: i64,
    session_id: i64,
    expires_at: i64,
    layer: i32,
}
pub async fn issue(
    db: &PgPool,
    secret: &[u8; 32],
    issuer: &str,
    subject: &str,
    name: &str,
    expires_at: i64,
    layer: i32,
) -> Result<Device, Error> {
    if name.trim().is_empty()
        || name.len() > 256
        || name.chars().any(char::is_control)
        || subject.len() > 512
    {
        return Err(Error::Bad);
    }
    let mut tx = db.begin().await?;
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO accounts(issuer,subject,display_name) VALUES ($1,$2,$3)
        ON CONFLICT (issuer,subject) DO UPDATE SET display_name=excluded.display_name WHERE accounts.id<1000000000000 AND accounts.enabled AND accounts.directory_active RETURNING id",
    )
        .bind(issuer).bind(subject).bind(name).fetch_optional(&mut *tx).await?.ok_or(Error::Denied)?;
    if issuer == crate::platform::COMMUNITY {
        sqlx::query("UPDATE accounts SET handle=subject WHERE id=$1 AND handle=''")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM devices d JOIN accounts a ON d.owner_id=a.id
         WHERE a.id=$1 AND d.generation=a.generation AND d.expires_at>clock_timestamp()",
    )
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;
    if count >= 16 {
        return Err(Error::Limit);
    }
    let api_token = hex::encode(rand::random::<[u8; 32]>());
    let token_hash = sha2::Sha256::digest(api_token.as_bytes());
    let mut nonce = [0; 32];
    OsRng.fill_bytes(&mut nonce);
    let key = derive(secret, &nonce);
    let kid = i64::from_le_bytes(Sha1::digest(key)[12..].try_into().unwrap());
    let salt = OsRng.next_u64() as i64;
    let session_id = OsRng.next_u64() as i64;
    sqlx::query(
        "INSERT INTO devices(key_id,owner_id,nonce,salt,session_id,expires_at,api_layer,generation,token_hash)
         SELECT $1,$2,$3,$4,$5,to_timestamp($6),$7,generation,$8 FROM accounts WHERE id=$2",
    )
    .bind(kid)
    .bind(user_id)
    .bind(nonce.as_slice())
    .bind(salt)
    .bind(session_id)
    .bind(expires_at as f64)
    .bind(layer)
    .bind(token_hash.as_slice())
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO audit(account_id,action) VALUES ($1,'login')")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Device {
        display_name: name.to_owned(),
        user_id,
        auth_key: hex::encode(key),
        api_token,
        salt,
        session_id,
        expires_at,
        layer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn claims_fail_closed() {
        let mut c: Claims = serde_json::from_str(
            r#"{"active":true,"iss":"corp","aud":["chat"],"scope":"openid tg.chat","sub":"abc","exp":4102444800}"#,
        ).unwrap();
        assert!(c.allowed("corp", "chat"));
        assert!(!c.allowed("other", "chat"));
        assert!(!c.allowed("corp", "other"));
        c.scope = "tg.chat.admin".into();
        assert!(!c.allowed("corp", "chat"));
        c.scope = "tg.chat".into();
        c.exp = 0;
        assert!(!c.allowed("corp", "chat"));
    }
}
