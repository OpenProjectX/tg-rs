//! Optional OIDC-gated MTProto 2.0 key rotation. State lives on the device
//! row so each request can reach a different replica. No legacy RSA padding.
use crate::{Error, Shared, now, wire::ige, workspace};
use axum::http::{HeaderMap, header};
use openssl::{
    bn::{BigNum, BigNumContext},
    pkey::Private,
    rsa::{Padding, Rsa},
};
use rand::{RngCore, rngs::OsRng};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use tl::Serializable;
type Result<T> = std::result::Result<T, Error>;

// Published Telegram DH group as encoded in grammers-mtproto (MIT/Apache-2.0).
const PRIME: [u8; 256] = [
    0xC7, 0x1C, 0xAE, 0xB9, 0xC6, 0xB1, 0xC9, 0x04, 0x8E, 0x6C, 0x52, 0x2F, 0x70, 0xF1, 0x3F, 0x73,
    0x98, 0x0D, 0x40, 0x23, 0x8E, 0x3E, 0x21, 0xC1, 0x49, 0x34, 0xD0, 0x37, 0x56, 0x3D, 0x93, 0x0F,
    0x48, 0x19, 0x8A, 0x0A, 0xA7, 0xC1, 0x40, 0x58, 0x22, 0x94, 0x93, 0xD2, 0x25, 0x30, 0xF4, 0xDB,
    0xFA, 0x33, 0x6F, 0x6E, 0x0A, 0xC9, 0x25, 0x13, 0x95, 0x43, 0xAE, 0xD4, 0x4C, 0xCE, 0x7C, 0x37,
    0x20, 0xFD, 0x51, 0xF6, 0x94, 0x58, 0x70, 0x5A, 0xC6, 0x8C, 0xD4, 0xFE, 0x6B, 0x6B, 0x13, 0xAB,
    0xDC, 0x97, 0x46, 0x51, 0x29, 0x69, 0x32, 0x84, 0x54, 0xF1, 0x8F, 0xAF, 0x8C, 0x59, 0x5F, 0x64,
    0x24, 0x77, 0xFE, 0x96, 0xBB, 0x2A, 0x94, 0x1D, 0x5B, 0xCD, 0x1D, 0x4A, 0xC8, 0xCC, 0x49, 0x88,
    0x07, 0x08, 0xFA, 0x9B, 0x37, 0x8E, 0x3C, 0x4F, 0x3A, 0x90, 0x60, 0xBE, 0xE6, 0x7C, 0xF9, 0xA4,
    0xA4, 0xA6, 0x95, 0x81, 0x10, 0x51, 0x90, 0x7E, 0x16, 0x27, 0x53, 0xB5, 0x6B, 0x0F, 0x6B, 0x41,
    0x0D, 0xBA, 0x74, 0xD8, 0xA8, 0x4B, 0x2A, 0x14, 0xB3, 0x14, 0x4E, 0x0E, 0xF1, 0x28, 0x47, 0x54,
    0xFD, 0x17, 0xED, 0x95, 0x0D, 0x59, 0x65, 0xB4, 0xB9, 0xDD, 0x46, 0x58, 0x2D, 0xB1, 0x17, 0x8D,
    0x16, 0x9C, 0x6B, 0xC4, 0x65, 0xB0, 0xD6, 0xFF, 0x9C, 0xA3, 0x92, 0x8F, 0xEF, 0x5B, 0x9A, 0xE4,
    0xE4, 0x18, 0xFC, 0x15, 0xE8, 0x3E, 0xBE, 0xA0, 0xF8, 0x7F, 0xA9, 0xFF, 0x5E, 0xED, 0x70, 0x05,
    0x0D, 0xED, 0x28, 0x49, 0xF4, 0x7B, 0xF9, 0x59, 0xD9, 0x56, 0x85, 0x0C, 0xE9, 0x29, 0x85, 0x1F,
    0x0D, 0x81, 0x15, 0xF6, 0x35, 0xB1, 0x05, 0xEE, 0x2E, 0x4E, 0x15, 0xD0, 0x4B, 0x24, 0x54, 0xBF,
    0x6F, 0x4F, 0xAD, 0xF0, 0x34, 0xB1, 0x04, 0x03, 0x11, 0x9C, 0xD8, 0xE3, 0xB9, 0x2F, 0xCC, 0x5B,
];
impl From<openssl::error::ErrorStack> for Error {
    fn from(_: openssl::error::ErrorStack) -> Self {
        Error::Denied
    }
}
pub fn load() -> anyhow::Result<Option<Rsa<Private>>> {
    let Some(path) = std::env::var_os("TG_RSA_PEM") else {
        return Ok(None);
    };
    let rsa = Rsa::private_key_from_pem(&std::fs::read(path)?)?;
    anyhow::ensure!(
        rsa.size() == 256 && rsa.check_key()?,
        "expected a dedicated 2048-bit RSA server key"
    );
    Ok(Some(rsa))
}
fn wrapping_key(secret: &[u8; 32]) -> Result<LessSafeKey> {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret);
    let derived = ring::hmac::sign(&key, b"tg-rs/device-wrap/v1");
    Ok(LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, derived.as_ref()).map_err(|_| Error::Busy)?,
    ))
}
fn seal(secret: &[u8; 32], kid: i64, purpose: &[u8], mut data: Vec<u8>) -> Result<Vec<u8>> {
    let nonce = rand::random::<[u8; 12]>();
    let aad = [purpose, &kid.to_le_bytes()].concat();
    wrapping_key(secret)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut data,
        )
        .map_err(|_| Error::Busy)?;
    data.extend(nonce);
    Ok(data)
}
pub fn unseal(secret: &[u8; 32], kid: i64, purpose: &[u8], blob: &[u8]) -> Result<Vec<u8>> {
    let (data, nonce) = blob.split_at(blob.len().checked_sub(12).ok_or(Error::Denied)?);
    let mut data = data.to_vec();
    let aad = [purpose, &kid.to_le_bytes()].concat();
    Ok(wrapping_key(secret)?
        .open_in_place(
            Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::Denied)?,
            Aad::from(aad),
            &mut data,
        )
        .map_err(|_| Error::Denied)?
        .to_vec())
}
fn fp(rsa: &Rsa<Private>) -> [u8; 8] {
    let data = [rsa.n().to_vec().to_bytes(), rsa.e().to_vec().to_bytes()].concat();
    Sha1::digest(data)[12..].try_into().unwrap()
}
fn tmp(new: &[u8], server: &[u8]) -> ([u8; 32], [u8; 32]) {
    let a = Sha1::digest([new, server].concat());
    let b = Sha1::digest([server, new].concat());
    let c = Sha1::digest([new, new].concat());
    (
        [a.as_slice(), &b[..12]].concat().try_into().unwrap(),
        [&b[12..], c.as_slice(), &new[..4]]
            .concat()
            .try_into()
            .unwrap(),
    )
}

fn exponentiate(base: &[u8], private: &[u8]) -> Result<Vec<u8>> {
    let mut ctx = BigNumContext::new_secure()?;
    let mut e = BigNum::from_slice(private)?;
    e.set_const_time();
    let mut result = BigNum::new_secure()?;
    result.mod_exp(
        BigNum::from_slice(base)?.as_ref(),
        &e,
        BigNum::from_slice(&PRIME)?.as_ref(),
        &mut ctx,
    )?;
    e.clear();
    Ok(result.to_vec_padded(256)?)
}
fn in_range(n: &[u8]) -> bool {
    n.len() == 256 && n[..8].iter().any(|v| *v != 0) && n[..8] < PRIME[..8]
}
fn prime() -> Result<u32> {
    let mut v = BigNum::new()?;
    v.generate_prime(31, false, None, None)?;
    Ok(u32::from_be_bytes(
        v.to_vec().try_into().map_err(|_| Error::Busy)?,
    ))
}

struct Step {
    reply: Vec<u8>,
    next: Option<Vec<u8>>,
    established: Option<(Vec<u8>, i64)>,
}
fn begin(nonce: &[u8], rsa: &Rsa<Private>, p: u32, q: u32) -> Result<Step> {
    if p >= q || nonce.len() != 16 {
        return Err(Error::Denied);
    }
    let mut state = nonce.to_vec();
    state.extend(rand::random::<[u8; 16]>());
    let mut reply = 0x05162463u32.to_le_bytes().to_vec();
    reply.extend(&state);
    state.extend(
        (u64::from(p) * u64::from(q))
            .to_be_bytes()
            .to_vec()
            .to_bytes(),
    );
    reply.extend(&state[32..]);
    state.extend(p.to_be_bytes().to_vec().to_bytes());
    state.extend(q.to_be_bytes().to_vec().to_bytes());
    reply.extend(0x1cb5c415u32.to_le_bytes());
    reply.extend(1u32.to_le_bytes());
    reply.extend(fp(rsa));
    Ok(Step {
        reply,
        next: Some(state),
        established: None,
    })
}

fn exchange(rsa: &Rsa<Private>, data: &[u8], state: &[u8]) -> Result<Step> {
    // Bounded TL layout for two four-byte primes, fingerprint and RSA block.
    if state.len() != 60
        || data.len() != 316
        || data[..32] != state[..32]
        || data[32..48] != state[44..]
        || data[48..56] != fp(rsa)
        || data[56..60] != [254, 0, 1, 0]
    {
        return Err(Error::Denied);
    }
    let mut block = [0u8; 256];
    if rsa.private_decrypt(&data[60..], &mut block, Padding::NONE)? != 256 {
        return Err(Error::Denied);
    }
    let hash = Sha256::digest(&block[32..]);
    let mut key = [0u8; 32];
    for (i, k) in key.iter_mut().enumerate() {
        *k = block[i] ^ hash[i]
    }
    ige::ige_decrypt(&mut block[32..], &key, &[0; 32]);
    block[32..224].reverse();
    let inner = &block[32..224];
    let expected = Sha256::new()
        .chain_update(key)
        .chain_update(inner)
        .finalize();
    if !bool::from(expected.ct_eq(&block[224..]))
        || inner[..4] != 0xa9f55f95u32.to_le_bytes()
        || inner[4..32] != state[32..]
        || inner[32..64] != state[..32]
        || inner[96..100] != 1i32.to_le_bytes()
    {
        return Err(Error::Denied);
    }
    let new = &inner[64..96];
    let mut private = [0u8; 256];
    OsRng.fill_bytes(&mut private);
    let public = exponentiate(&[3], &private)?;
    if !in_range(&public) {
        return Err(Error::Denied);
    }
    let mut answer = 0xb5890dbau32.to_le_bytes().to_vec();
    answer.extend(&state[..32]);
    answer.extend(3i32.to_le_bytes());
    answer.extend(PRIME.to_vec().to_bytes());
    answer.extend(public.to_bytes());
    answer.extend((now() as i32).to_le_bytes());
    let mut encrypted = Sha1::digest(&answer).to_vec();
    encrypted.extend(answer);
    let size = encrypted.len();
    encrypted.resize(size.next_multiple_of(16), 0);
    OsRng.fill_bytes(&mut encrypted[size..]);
    let (key, iv) = tmp(new, &state[16..32]);
    ige::ige_encrypt(&mut encrypted, &key, &iv);
    let mut reply = 0xd0e8075cu32.to_le_bytes().to_vec();
    reply.extend(&state[..32]);
    reply.extend(encrypted.to_bytes());
    Ok(Step {
        reply,
        next: Some([&state[..32], new, &private].concat()),
        established: None,
    })
}

fn finish(data: &[u8], state: &[u8]) -> Result<Step> {
    if state.len() != 320
        || data.len() != 372
        || data[..32] != state[..32]
        || data[32..36] != [254, 80, 1, 0]
    {
        return Err(Error::Denied);
    }
    let mut body = data[36..].to_vec();
    let new = &state[32..64];
    let (key, iv) = tmp(new, &state[16..32]);
    ige::ige_decrypt(&mut body, &key, &iv);
    // SHA1 plus 304-byte client_DH_inner_data and 12 alignment bytes.
    if !bool::from(Sha1::digest(&body[20..324]).ct_eq(&body[..20]))
        || body[20..24] != 0x6643b654u32.to_le_bytes()
        || body[24..56] != state[..32]
        || body[56..64] != [0; 8]
        || body[64..68] != [254, 0, 1, 0]
        || !in_range(&body[68..324])
    {
        return Err(Error::Denied);
    }
    let shared = exponentiate(&body[68..324], &state[64..])?;
    let aux = Sha1::digest(&shared);
    let proof = Sha1::new()
        .chain_update(new)
        .chain_update([1])
        .chain_update(&aux[..8])
        .finalize();
    let mut reply = 0x3bcbf734u32.to_le_bytes().to_vec();
    reply.extend(&state[..32]);
    reply.extend(&proof[4..]);
    let salt = i64::from_le_bytes(new[..8].try_into().unwrap())
        ^ i64::from_le_bytes(state[16..24].try_into().unwrap());
    Ok(Step {
        reply,
        next: None,
        established: Some((shared, salt)),
    })
}

pub async fn handle(
    app: &Shared,
    h: &HeaderMap,
    frame: &[u8],
) -> Result<([(header::HeaderName, &'static str); 1], Vec<u8>)> {
    let rsa = app.rsa.as_ref().ok_or(Error::Denied)?.clone();
    let _permit = app.slots.try_acquire().map_err(|_| Error::Busy)?;
    if !(24..=512).contains(&frame.len())
        || frame.len() != 20 + u32::from_le_bytes(frame[16..20].try_into().unwrap()) as usize
    {
        return Err(Error::Bad);
    }
    let mid = i64::from_le_bytes(frame[8..16].try_into().unwrap());
    if mid & 3 != 0 || !(-30..=300).contains(&(now() - (mid >> 32))) {
        return Err(Error::Denied);
    }
    let (_, kid) = workspace::authenticate(app, h).await?;
    let mut tx = app.db.begin().await?;
    let (prev, stored): (i64, Option<Vec<u8>>) = sqlx::query_as(
        "SELECT handshake_mid,CASE WHEN handshake_deadline>clock_timestamp() THEN handshake END
        FROM devices WHERE key_id=$1 AND expires_at>clock_timestamp() FOR UPDATE",
    )
    .bind(kid)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Denied)?;
    if mid <= prev {
        return Err(Error::Denied);
    }
    let state = stored
        .map(|s| unseal(&app.secret, kid, b"exchange", &s))
        .transpose()?
        .unwrap_or_default();
    let tag = u32::from_le_bytes(frame[20..24].try_into().unwrap());
    let data = frame[24..].to_vec();
    let step = tokio::task::spawn_blocking(move || match tag {
        0xbe7e8ef1 => {
            let (a, b) = (prime()?, prime()?);
            begin(&data, &rsa, a.min(b), a.max(b))
        }
        0xd712e4be => exchange(&rsa, &data, &state),
        0xf5045f1f => finish(&data, &state),
        _ => Err(Error::Denied),
    })
    .await
    .map_err(|_| Error::Busy)??;
    if let Some((key, salt)) = step.established {
        let new_id = i64::from_le_bytes(Sha1::digest(&key)[12..].try_into().unwrap());
        let wrapped = seal(&app.secret, new_id, b"key", key)?;
        sqlx::query("UPDATE devices SET key_id=$2,wrapped_key=$3,salt=$4,handshake_mid=$5,handshake=NULL,
            handshake_deadline=NULL,last_seq=-1,last_request=0,last_response=0,response_count=0 WHERE key_id=$1")
            .bind(kid).bind(new_id).bind(wrapped).bind(salt).bind(mid).execute(&mut *tx).await?;
    } else if let Some(next) = step.next {
        let wrapped = seal(&app.secret, kid, b"exchange", next)?;
        sqlx::query("UPDATE devices SET handshake=$2,handshake_deadline=clock_timestamp()+interval '60 seconds',handshake_mid=$3 WHERE key_id=$1")
            .bind(kid).bind(wrapped).bind(mid).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    let mut packet = vec![0; 8];
    let id = crate::wire::message_id(0)?;
    packet.extend(id.to_le_bytes());
    packet.extend((step.reply.len() as u32).to_le_bytes());
    packet.extend(step.reply);
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], packet))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_exchange_and_device_binding() -> anyhow::Result<()> {
        let rsa = Rsa::generate(2048)?;
        let nonce = rand::random::<[u8; 16]>();
        let (p, q) = (prime().unwrap(), prime().unwrap());
        let step = begin(&nonce, &rsa, p.min(q), p.max(q)).unwrap();
        let state = step.next.unwrap();
        let mut inner = 0xa9f55f95u32.to_le_bytes().to_vec();
        inner.extend(&state[32..]);
        inner.extend(&state[..32]);
        let new = rand::random::<[u8; 32]>();
        inner.extend(new);
        inner.extend(1u32.to_le_bytes());
        inner.resize(192, 0);
        OsRng.fill_bytes(&mut inner[100..]);
        // Client fixture constructs RSA_PAD for the ephemeral test server.
        let mut cipher = [0; 256];
        loop {
            let key = rand::random::<[u8; 32]>();
            let mut block = inner.clone();
            block.reverse();
            block.extend(
                Sha256::new()
                    .chain_update(key)
                    .chain_update(&inner)
                    .finalize(),
            );
            ige::ige_encrypt(&mut block, &key, &[0; 32]);
            let mut full = Sha256::digest(&block).to_vec();
            for (v, k) in full.iter_mut().zip(key) {
                *v ^= k
            }
            full.extend(block);
            if full < rsa.n().to_vec() {
                rsa.public_encrypt(&full, &mut cipher, Padding::NONE)?;
                break;
            }
        }
        let request = [
            &state[..32],
            &state[44..],
            &fp(&rsa),
            &cipher.to_vec().to_bytes(),
        ]
        .concat();
        let step = exchange(&rsa, &request, &state).unwrap();
        let mut reply = step.reply[40..].to_vec();
        let (key, iv) = tmp(&new, &state[16..32]);
        ige::ige_decrypt(&mut reply, &key, &iv);
        assert_eq!(&reply[20..24], &0xb5890dbau32.to_le_bytes());
        let public = &reply[324..580];
        let mut b = [0; 256];
        OsRng.fill_bytes(&mut b);
        let shared = exponentiate(public, &b).unwrap();
        let mut body = 0x6643b654u32.to_le_bytes().to_vec();
        body.extend(&state[..32]);
        body.extend(0u64.to_le_bytes());
        body.extend(exponentiate(&[3], &b).unwrap().to_bytes());
        let mut encrypted = Sha1::digest(&body).to_vec();
        encrypted.extend(body);
        encrypted.extend(rand::random::<[u8; 12]>());
        ige::ige_encrypt(&mut encrypted, &key, &iv);
        let mut last = [&state[..32], &encrypted.to_bytes()].concat();
        let state = step.next.unwrap();
        let agreed = finish(&last, &state).unwrap().established.unwrap().0;
        assert_eq!(shared, agreed);
        last[50] ^= 1;
        assert!(finish(&last, &state).is_err());
        let wrapped = seal(&new, 1, b"key", shared.clone()).unwrap();
        assert_eq!(unseal(&new, 1, b"key", &wrapped).unwrap(), shared);
        assert!(unseal(&new, 2, b"key", &wrapped).is_err());
        Ok(())
    }
}
