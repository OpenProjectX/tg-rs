//! MTProto 2.0 encrypted HTTP transport. One content-related RPC per request.
//! Device enrollment pins a single session, salt and API layer for at most 15 minutes.
use crate::{Error, Shared, auth, now, rpc};
use axum::{body::Bytes, extract::State, http::header, response::IntoResponse};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
#[path = "../vendor/aes.rs"]
pub(crate) mod ige;

fn digest(a: &[u8], b: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(a)
        .chain_update(b)
        .finalize()
        .into()
}
// https://core.telegram.org/mtproto/description#defining-aes-key-and-initialization-vector
fn material(k: &[u8; 256], msg: &[u8], x: usize) -> ([u8; 32], [u8; 32]) {
    let a = digest(msg, &k[x..x + 36]);
    let b = digest(&k[x + 40..x + 76], msg);
    let key = [&a[..8], &b[8..24], &a[24..]].concat();
    let iv = [&b[..8], &a[8..24], &b[24..]].concat();
    (key.try_into().unwrap(), iv.try_into().unwrap())
}
fn long(data: &[u8]) -> i64 {
    i64::from_le_bytes(data[..8].try_into().unwrap())
}
fn int(data: &[u8]) -> i32 {
    i32::from_le_bytes(data[..4].try_into().unwrap())
}

fn decrypt(key: &[u8; 256], frame: &[u8]) -> Result<Vec<u8>, Error> {
    if frame.len() < 72 || !(frame.len() - 24).is_multiple_of(16) {
        return Err(Error::Denied);
    }
    let (k, iv) = material(key, &frame[8..24], 0);
    let mut body = frame[24..].to_vec();
    ige::ige_decrypt(&mut body, &k, &iv);
    let hash = digest(&key[88..120], &body);
    if !bool::from(hash[8..24].ct_eq(&frame[8..24])) {
        return Err(Error::Denied);
    }
    let len = int(&body[28..]) as usize;
    if !(4..=body.len() - 32).contains(&len)
        || !len.is_multiple_of(4)
        || !(12..=1024).contains(&(body.len() - 32 - len))
    {
        return Err(Error::Denied);
    }
    body.truncate(32 + len);
    Ok(body)
}

fn encrypt(key: &[u8; 256], kid: i64, mut data: Vec<u8>) -> Vec<u8> {
    let end = data.len();
    data.resize((end + 12).next_multiple_of(16), 0);
    OsRng.fill_bytes(&mut data[end..]);
    let hash = digest(&key[96..128], &data);
    let msg = &hash[8..24];
    let (k, iv) = material(key, msg, 8);
    ige::ige_encrypt(&mut data, &k, &iv);
    [&kid.to_le_bytes()[..], msg, &data].concat()
}

#[derive(sqlx::FromRow)]
struct Device {
    nonce: Vec<u8>,
    wrapped_key: Option<Vec<u8>>,
    owner_id: i64,
    session_id: i64,
    salt: i64,
    api_layer: i32,
    last_request: i64,
    last_response: i64,
    last_seq: i32,
    response_count: i32,
}
pub async fn handle(
    State(app): State<Shared>,
    headers: axum::http::HeaderMap,
    frame: Bytes,
) -> Result<impl IntoResponse, Error> {
    if frame.len() >= 20 && long(&frame) == 0 {
        return crate::negotiation::handle(&app, &headers, &frame).await;
    }
    if frame.len() < 72 {
        return Err(Error::Denied);
    }
    let kid = long(&frame);
    let mut wait = headers.get("x-tg-wait").is_some_and(|v| v == "1");
    loop {
        let permit = app.slots.try_acquire().map_err(|_| Error::Busy)?;
        let mut tx = app.db.begin().await?;
        let issuer = app.idp.issuer();
        let d: Device = sqlx::query_as(
        "SELECT d.nonce,d.wrapped_key,d.owner_id,d.session_id,d.salt,d.api_layer,
          d.last_request,d.last_response,d.last_seq,d.response_count
        FROM devices d JOIN accounts a ON a.id=d.owner_id WHERE key_id=$1 AND a.enabled AND a.directory_active AND a.issuer=$2
        AND a.generation=d.generation AND expires_at>clock_timestamp() FOR UPDATE OF d",
        )
        .bind(kid).bind(issuer).fetch_optional(&mut *tx).await?.ok_or(Error::Denied)?;
        let key = match d.wrapped_key {
            Some(w) => crate::negotiation::unseal(&app.secret, kid, b"key", &w)?
                .try_into()
                .map_err(|_| Error::Denied)?,
            None => auth::derive(&app.secret, &d.nonce),
        };
        let body = decrypt(&key, &frame)?;
        let req = long(&body[16..]);
        let seq = int(&body[24..]);
        let ping = matches!(
            (int(&body[32..]) as u32, body.len()),
            (0x7abe77ec, 44) | (0xf3427b8c, 48)
        );
        let age = now() - (req >> 32);
        if long(&body) != d.salt
            || long(&body[8..]) != d.session_id
            || req <= d.last_request
            || req & 3 != 0
            || req as u32 == 0
            || !(-30..=300).contains(&age)
            || seq < 0
            || seq < d.last_seq
            || (!ping && (seq == d.last_seq || seq % 2 != 1))
        {
            return Err(Error::Denied);
        }
        if wait && let Some(pts) = rpc::cursor(&body[32..]) {
            let _waiting = app.waiting.try_acquire().map_err(|_| Error::Busy)?;
            tx.rollback().await?;
            drop(permit);
            app.hints.wait(&app.db, d.owner_id, pts).await?;
            // Revalidate expiry, revocation and replay state after releasing the connection.
            wait = false;
            continue;
        }
        let id = message_id(d.last_response)?;
        let mut data = body[..16].to_vec();
        data.extend(id.to_le_bytes());
        if ping {
            // Pong is a service message, outside rpc_result and the content counter.
            data.extend((2 * d.response_count).to_le_bytes());
            data.extend(20i32.to_le_bytes());
            data.extend(0x347773c5u32.to_le_bytes());
            data.extend(req.to_le_bytes());
            data.extend(&body[36..44]);
        } else {
            // Commit the receipt even for a typed RPC error, never partial effects.
            use sqlx::Acquire;
            let mut op = tx.begin().await?;
            let result = rpc::dispatch(&mut op, d.owner_id, kid, d.api_layer, &body[32..]).await;
            let bytes = match result {
                Ok(v) => {
                    op.commit().await?;
                    v
                }
                Err(Error::Rpc(code, msg)) => {
                    op.rollback().await?;
                    rpc::error(code, msg)
                }
                Err(Error::Bad) => {
                    op.rollback().await?;
                    rpc::error(400, "INPUT_INVALID")
                }
                Err(e) => return Err(e),
            };
            data.extend((2 * d.response_count + 1).to_le_bytes());
            data.extend((12 + bytes.len() as i32).to_le_bytes());
            data.extend(0xf35c6d01u32.to_le_bytes());
            data.extend(req.to_le_bytes());
            data.extend(bytes);
        }
        // RPC effects, replay protection and response sequence advance together.
        sqlx::query(
            "UPDATE devices SET last_request=$2,last_seq=$3,last_response=$4,
            response_count=response_count+$5 WHERE key_id=$1",
        )
        .bind(kid)
        .bind(req)
        .bind(seq)
        .bind(id)
        .bind(i32::from(!ping))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok((
            [(header::CONTENT_TYPE, "application/octet-stream")],
            encrypt(&key, kid, data),
        ));
    }
}

pub fn message_id(previous: i64) -> Result<i64, Error> {
    let clock = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Busy)?;
    let id = ((clock.as_secs() as i64) << 32
        | (((clock.subsec_nanos() as i64) << 32) / 1_000_000_000) & !3
        | 1)
    .max(previous + 4);
    Ok(id)
}

#[test]
fn reject_malformed_frame_corpus() {
    use rand::{RngCore, SeedableRng};
    let mut rng = rand::rngs::StdRng::seed_from_u64(123);
    let mut frame = [0; 24576];
    rng.fill_bytes(&mut frame);
    for len in (0..1024).chain((1024..=frame.len()).step_by(127)) {
        assert!(decrypt(&[0; 256], &frame[..len]).is_err());
    }
}
