//! Only the IM service talks to the broker. A device can subscribe only to
//! its own opaque topic. Never forward client URLs, headers or topic names.
use crate::{Error, Shared, workspace};
use axum::{
    body::{Body, Bytes},
    extract::State,
    http::HeaderMap,
};
use std::{env, time::Duration};
use tokio::time::timeout;

#[derive(Clone)]
pub struct Broker {
    url: String,
    token: String,
    client: reqwest::Client,
}

impl Broker {
    pub fn load() -> anyhow::Result<Option<Self>> {
        let Ok(raw) = env::var("TG_NTFY_URL") else {
            return Ok(None);
        };
        let url = reqwest::Url::parse(&raw)?;
        anyhow::ensure!(
            (url.scheme() == "https"
                || (url.scheme() == "http" && url.host_str() == Some("127.0.0.1")))
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "invalid TG_NTFY_URL"
        );
        let token = env::var("TG_NTFY_TOKEN")?;
        anyhow::ensure!(
            token.starts_with("tk_") && token.len() >= 32,
            "invalid ntfy token"
        );
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .build()?;
        Ok(Some(Self {
            url: raw.trim_end_matches('/').into(),
            token,
            client,
        }))
    }

    pub async fn publish(&self, topic: &str) -> anyhow::Result<u16> {
        let r = self
            .client
            .post(format!("{}/{topic}", self.url))
            .bearer_auth(&self.token)
            .header("X-Firebase", "no")
            .header("X-Cache", "no")
            .timeout(Duration::from_secs(8))
            .body("sync")
            .send()
            .await?;
        anyhow::ensure!(r.status() == 200);
        let event: serde_json::Value = r.json().await?;
        anyhow::ensure!(event["event"] == "message" && event["topic"] == topic);
        Ok(200)
    }
}

async fn topic(app: &Shared, h: &HeaderMap) -> Result<String, Error> {
    let (_, kid) = workspace::authenticate(app, h).await?;
    sqlx::query_scalar("SELECT token FROM push_devices WHERE device=$1 AND provider='ntfy'")
        .bind(kid)
        .fetch_optional(&app.db)
        .await?
        .ok_or(Error::Bad)
}

pub async fn subscribe(
    State(app): State<Shared>,
    h: HeaderMap,
) -> Result<([(&'static str, &'static str); 2], Body), Error> {
    let broker = app.ntfy.as_ref().ok_or(Error::Busy)?;
    let key = topic(&app, &h).await?;
    let permit = app
        .streams
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::Busy)?;
    let mut upstream = broker
        .client
        .get(format!("{}/{key}/json", broker.url))
        .bearer_auth(&broker.token)
        .send()
        .await
        .map_err(|_| Error::Busy)?;
    if upstream.status() != 200 {
        return Err(Error::Busy);
    }
    let mut shutdown = app.shutdown.subscribe();
    if *shutdown.borrow() {
        return Err(Error::Busy);
    }
    let events = async_stream::stream! {
        let _permit=permit;
        let mut line=Vec::new();
        loop {
            let chunk=tokio::select!{
                _=shutdown.changed()=>break,
                value=timeout(Duration::from_secs(65),upstream.chunk())=>value,
            };
            let Ok(Ok(Some(chunk)))=chunk else {break};
            match topic(&app,&h).await {
                Ok(current) if current==key=>(),
                Err(Error::Denied)=>{
                    yield Ok::<Bytes,std::convert::Infallible>(Bytes::from_static(b"revoked\n"));
                    break;
                },
                _=>break,
            }
            for byte in chunk.iter().copied(){
                if byte!=b'\n'{
                    if line.len()>=8192 {return;}
                    line.push(byte);
                    continue;
                }
                let Ok(event)=serde_json::from_slice::<serde_json::Value>(&line) else {return;};
                line.clear();
                if event["topic"]!=key {return;}
                let signal:&'static [u8]=match event["event"].as_str(){
                    Some("open")=>b"open\n",
                    Some("keepalive")=>b"keepalive\n",
                    Some("message") if event["message"]=="sync"=>b"sync\n",
                    _=>continue,
                };
                yield Ok(Bytes::from_static(signal));
            }
        }
    };
    Ok((
        [("content-type", "text/plain"), ("x-accel-buffering", "no")],
        Body::from_stream(events),
    ))
}
