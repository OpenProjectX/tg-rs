//! Short-lived, single-use community enrolment. No address or plaintext OTP in Postgres.
use crate::{Error, Shared, auth, now, platform};
use axum::{Json, extract::State, http::HeaderMap};
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor, message::Mailbox,
    transport::smtp::authentication::Credentials,
};
use rand::Rng;
use ring::hmac;
use serde_json::{Value, json};
use std::{env, time::Duration};

pub struct Delivery {
    pub mail: Option<(AsyncSmtpTransport<Tokio1Executor>, Mailbox)>,
    pub sms: Option<(reqwest::Client, reqwest::Url, String)>,
}
impl Delivery {
    pub fn new(community: bool) -> anyhow::Result<Self> {
        let mut delivery = Self {
            mail: None,
            sms: None,
        };
        if !community {
            return Ok(delivery);
        }
        if let Ok(host) = env::var("TG_SMTP_HOST") {
            let sender = env::var("TG_SMTP_FROM")?.parse()?;
            let user = env::var("TG_SMTP_USER")?;
            let password = env::var("TG_SMTP_PASSWORD")?;
            anyhow::ensure!(!user.is_empty() && !password.is_empty());
            let relay = AsyncSmtpTransport::<Tokio1Executor>::relay(&host)?
                .port(
                    env::var("TG_SMTP_PORT")
                        .unwrap_or_else(|_| "465".into())
                        .parse()?,
                )
                .credentials(Credentials::new(user, password))
                .timeout(Some(Duration::from_secs(8)))
                .build();
            delivery.mail = Some((relay, sender));
        }
        if let Ok(endpoint) = env::var("TG_SMS_URL") {
            let url = reqwest::Url::parse(&endpoint)?;
            let token = env::var("TG_SMS_TOKEN")?;
            anyhow::ensure!(
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && !token.is_empty()
            );
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(8))
                .build()?;
            delivery.sms = Some((client, url, token));
        }
        Ok(delivery)
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    method: String,
    address: String,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verify {
    challenge: String,
    code: String,
}
fn mac(app: &Shared, s: String) -> Vec<u8> {
    hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, &app.secret),
        s.as_bytes(),
    )
    .as_ref()
    .to_vec()
}
pub async fn start(
    State(app): State<Shared>,
    Json(input): Json<Target>,
) -> Result<Json<Value>, Error> {
    let _permit = app.slots.try_acquire().map_err(|_| Error::Busy)?;
    let address = input.address.trim().to_ascii_lowercase();
    match input.method.as_str() {
        "phone"
            if app.delivery.sms.is_some()
                && (9..=16).contains(&address.len())
                && address.starts_with('+')
                && !address.starts_with("+0")
                && address[1..].bytes().all(|b| b.is_ascii_digit()) => {}
        "email"
            if app.delivery.mail.is_some()
                && address.len() <= 254
                && address.is_ascii()
                && !address.chars().any(char::is_control)
                && address.parse::<lettre::Address>().is_ok() => {}
        _ => return Err(Error::Bad),
    }
    let identity = format!(
        "member_{}",
        hex::encode(&mac(&app, format!("registration:{}:{address}", input.method))[..12])
    );
    let ticket = hex::encode(rand::random::<[u8; 24]>());
    let code = format!("{:06}", rand::rngs::OsRng.gen_range(0..1_000_000));
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(88326401)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM registration WHERE created<now()-interval '10 minutes'")
        .execute(&mut *tx)
        .await?;
    let inserted=sqlx::query("INSERT INTO registration(identity,ticket,proof)
 SELECT $1,$2,$3 WHERE (SELECT count(*) FROM registration WHERE created>now()-interval '1 minute')<30
 AND NOT EXISTS(SELECT FROM community_keys WHERE handle=$1)
 ON CONFLICT(identity) DO UPDATE SET ticket=$2,proof=$3,attempts=0,created=now(),delivered=false WHERE registration.created<now()-interval '1 minute'")
 .bind(identity).bind(&ticket).bind(mac(&app,format!("otp:{ticket}:{code}"))).execute(&mut *tx).await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::Limit);
    }
    tx.commit().await?;
    let text = format!(
        "Your OpenProjectX sign-in code is {code}. It expires in five minutes. Do not share this code."
    );
    if input.method == "email" {
        let (smtp, from) = app.delivery.mail.as_ref().ok_or(Error::Denied)?;
        let message = Message::builder()
            .from(from.clone())
            .to(Mailbox::new(None, address.parse().map_err(|_| Error::Bad)?))
            .subject("OpenProjectX verification")
            .body(text)
            .map_err(|_| Error::Bad)?;
        smtp.send(message).await.map_err(|_| Error::Busy)?;
    } else {
        let (client, url, token) = app.delivery.sms.as_ref().ok_or(Error::Denied)?;
        let result = client
            .post(url.clone())
            .bearer_auth(token)
            .json(&json!({"to":address,"text":text}))
            .send()
            .await
            .map_err(|_| Error::Busy)?;
        if !result.status().is_success() {
            return Err(Error::Busy);
        }
    }
    sqlx::query("UPDATE registration SET delivered=true WHERE ticket=$1")
        .bind(&ticket)
        .execute(&app.db)
        .await?;
    Ok(Json(json!({"challenge":ticket})))
}
pub async fn verify(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(input): Json<Verify>,
) -> Result<Json<auth::Device>, Error> {
    if !matches!(app.idp, auth::Backend::Community)
        || input.challenge.len() != 48
        || input.code.len() != 6
    {
        return Err(Error::Denied);
    }
    let layer = auth::layer(&headers)?;
    let _permit = app.slots.try_acquire().map_err(|_| Error::Busy)?;
    let name: Option<String> = sqlx::query_scalar(
        "UPDATE registration SET attempts=attempts+1,delivered=(proof<>$2)
 WHERE ticket=$1 AND delivered AND attempts<5 AND created>now()-interval '5 minutes'
 RETURNING CASE WHEN proof=$2 THEN identity END",
    )
    .bind(&input.challenge)
    .bind(mac(&app, format!("otp:{}:{}", input.challenge, input.code)))
    .fetch_optional(&app.db)
    .await?
    .flatten();
    let name = name.ok_or(Error::Denied)?;
    Ok(Json(
        auth::issue(
            &app.db,
            &app.secret,
            platform::COMMUNITY,
            &name,
            &name,
            now() + 90 * 86400,
            layer,
        )
        .await?,
    ))
}
