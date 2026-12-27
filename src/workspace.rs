//! HTTPS companion API for the Android enterprise account. Direct messages,
//! cursors, device lifetimes and account gates are shared with MTProto.
use crate::{Error, Shared, rpc};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use object_store::{ObjectStore, ObjectStoreExt, aws::AmazonS3Builder};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::env;
type Result<T> = std::result::Result<T, Error>;

pub fn storage() -> anyhow::Result<Option<Box<dyn ObjectStore>>> {
    let Ok(bucket) = env::var("TG_BUCKET") else {
        return Ok(None);
    };
    let endpoint = env::var("TG_S3_ENDPOINT")?;
    let url = reqwest::Url::parse(&endpoint)?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost"));
    anyhow::ensure!(url.scheme() == "https" || local, "use HTTPS for S3");
    Ok(Some(Box::new(
        AmazonS3Builder::new()
            .with_bucket_name(bucket)
            .with_endpoint(endpoint)
            .with_allow_http(local)
            .with_region(env::var("TG_S3_REGION").unwrap_or("us-east-1".into()))
            .with_access_key_id(env::var("TG_S3_KEY")?)
            .with_secret_access_key(env::var("TG_S3_SECRET")?)
            .build()?,
    )))
}
pub async fn discovery(State(app): State<Shared>) -> Result<Json<Value>> {
    let files = app.files.is_some();
    match &app.idp {
        crate::auth::Backend::Local => Err(Error::Denied),
        crate::auth::Backend::Ldap(_) => Ok(Json(json!({"auth":"ldap","files":files}))),
        crate::auth::Backend::Oidc(p) => {
            let client = env::var("TG_PUBLIC_CLIENT_ID").map_err(|_| Error::Busy)?;
            Ok(Json(
                json!({"auth":"oidc","issuer":p.issuer,"client_id":client,"files":files}),
            ))
        }
    }
}
pub async fn authenticate(app: &Shared, h: &HeaderMap) -> Result<(i64, i64)> {
    let token = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|s| s.len() == 64)
        .ok_or(Error::Denied)?;
    let issuer = app.idp.issuer();
    sqlx::query_as("SELECT a.id,d.key_id FROM accounts a JOIN devices d ON a.id=d.owner_id
        WHERE token_hash=$1 AND a.issuer=$2 AND enabled AND a.generation=d.generation AND expires_at>clock_timestamp()")
        .bind(Sha256::digest(token.as_bytes()).as_slice()).bind(issuer).fetch_optional(&app.db).await?.ok_or(Error::Denied)
}

/// An enrolled fork sends a boxed TL request over authenticated HTTPS.
/// Unlike /api there is no MTProto envelope on this transport.
pub async fn mobile_rpc(
    State(app): State<Shared>,
    h: HeaderMap,
    body: Bytes,
) -> Result<impl axum::response::IntoResponse> {
    let _permit = app.slots.try_acquire().map_err(|_| Error::Busy)?;
    let (me, kid) = authenticate(&app, &h).await?;
    let mut tx = app.db.begin().await?;
    let result = rpc::dispatch(&mut tx, me, kid, 237, &body).await;
    let bytes = match result {
        Ok(bytes) => {
            tx.commit().await?;
            bytes
        }
        Err(Error::Rpc(code, text)) => rpc::error(code, text),
        Err(Error::Bad) => rpc::error(400, "INPUT_INVALID"),
        Err(other) => return Err(other),
    };
    Ok((
        [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
        bytes,
    ))
}

#[derive(Deserialize)]
pub struct Create {
    title: String,
    broadcast: bool,
    members: Vec<i64>,
}
pub async fn create(
    State(app): State<Shared>,
    h: HeaderMap,
    Json(mut r): Json<Create>,
) -> Result<Json<Value>> {
    let (me, _) = authenticate(&app, &h).await?;
    r.members.push(me);
    r.members.sort_unstable();
    r.members.dedup();
    if r.title.trim().is_empty()
        || r.title.chars().count() > 100
        || r.title.chars().any(char::is_control)
        || !(2..=500).contains(&r.members.len())
    {
        return Err(Error::Bad);
    }
    let mut tx = app.db.begin().await?;
    let found: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM accounts WHERE id=ANY($1) AND enabled
        AND issuer=(SELECT issuer FROM accounts WHERE id=$2) ORDER BY id FOR SHARE",
    )
    .bind(&r.members)
    .bind(me)
    .fetch_all(&mut *tx)
    .await?;
    if found != r.members {
        return Err(Error::Denied);
    }
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO rooms(owner_id,title,broadcast) VALUES($1,$2,$3) RETURNING id",
    )
    .bind(me)
    .bind(r.title.trim())
    .bind(r.broadcast)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO members(room,member) SELECT $1,unnest($2::bigint[])")
        .bind(id)
        .bind(r.members)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"peer":-id})))
}
#[derive(Deserialize)]
pub struct Page {
    #[serde(default)]
    pub after: i64,
}
pub async fn dialogs(
    State(app): State<Shared>,
    h: HeaderMap,
    Query(page): Query<Page>,
) -> Result<Json<Value>> {
    let (me, _) = authenticate(&app, &h).await?;
    if page.after < 0 {
        return Err(Error::Bad);
    }
    #[derive(sqlx::FromRow, serde::Serialize)]
    struct Dialog {
        peer: i64,
        title: String,
        kind: String,
        writable: bool,
        last: i32,
        read: i32,
        unread: i32,
        preview: Option<String>,
        sent_at: Option<i32>,
        sender: Option<i64>,
    }
    let mut entries: Vec<Dialog> = sqlx::query_as(
        "WITH peers AS (
           SELECT a.id peer,CASE WHEN a.id=$1 THEN 'Saved Messages' ELSE a.display_name END title,
               CASE WHEN a.id=$1 THEN 'saved' ELSE 'user' END kind,true writable,
               coalesce(d.pts,0) AS last,d.preview,d.sent_at,d.sender
           FROM accounts a LEFT JOIN LATERAL (
               SELECT i.pts,left(m.body,160) preview,m.sent_at,m.sender
               FROM inbox i JOIN messages m USING(sender,random_id)
               WHERE i.owner_id=$1 AND i.peer=a.id ORDER BY i.pts DESC LIMIT 1
           ) d ON true
           WHERE a.enabled AND a.issuer=(SELECT issuer FROM accounts WHERE id=$1)
           UNION ALL
           SELECT -r.id,r.title,CASE WHEN broadcast THEN 'channel' ELSE 'group' END,
               NOT r.broadcast OR r.owner_id=$1,r.last_id,left(post.body,160),post.sent_at,post.sender
           FROM rooms r JOIN members m ON m.room=r.id
           LEFT JOIN posts post ON post.room=r.id AND post.id=r.last_id WHERE m.member=$1
         ) SELECT p.*,coalesce(t.through_id,0) AS read,
           CASE WHEN p.peer<0 THEN
             (SELECT count(*)::int FROM posts WHERE room=-p.peer AND sender<>$1 AND id>coalesce(t.through_id,0))
           ELSE
             (SELECT count(*)::int FROM inbox i WHERE i.owner_id=$1 AND i.peer=p.peer
               AND i.sender<>$1 AND i.pts>coalesce(t.through_id,0))
           END unread
           FROM peers p LEFT JOIN receipts t ON t.peer=p.peer AND t.owner_id=$1
           ORDER BY p.sent_at DESC NULLS LAST,p.last DESC,(p.peer=$1) DESC,p.peer LIMIT 101 OFFSET $2")
         .bind(me).bind(page.after).fetch_all(&app.db).await?;
    let more = entries.len() > 100;
    entries.truncate(100);
    Ok(Json(json!({"user_id":me,"dialogs":entries,"more":more})))
}
async fn member(db: &PgPool, me: i64, room: i64) -> Result<()> {
    sqlx::query("SELECT 1 FROM members WHERE room=$1 AND member=$2")
        .bind(room)
        .bind(me)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Denied)?;
    Ok(())
}
fn room(peer: i64) -> Result<i64> {
    peer.checked_neg().filter(|v| *v > 0).ok_or(Error::Bad)
}
#[derive(Deserialize)]
pub struct History {
    #[serde(default)]
    after: Option<i32>,
    #[serde(default)]
    before: Option<i32>,
}
#[derive(sqlx::FromRow, serde::Serialize)]
struct Item {
    id: i32,
    sender: i64,
    name: String,
    body: String,
    sent_at: i32,
    file_id: Option<String>,
    filename: Option<String>,
    seen: bool,
}
pub async fn history(
    State(app): State<Shared>,
    h: HeaderMap,
    Path(peer): Path<i64>,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let (me, _) = authenticate(&app, &h).await?;
    let after = q.after.unwrap_or(0);
    let before = q.before.unwrap_or(i32::MAX);
    if after < 0 || before <= after {
        return Err(Error::Bad);
    }
    let query = if peer > 0 {
        "SELECT i.pts id,m.sender,a.display_name name,m.body,m.sent_at,m.file_id,f.name filename,
            ($1=$2 OR coalesce(other.pts<=r.through_id,false)) seen FROM inbox i JOIN messages m USING(sender,random_id)
         JOIN accounts a ON a.id=m.sender LEFT JOIN files f ON m.file_id=f.id
         LEFT JOIN inbox other ON other.sender=m.sender AND other.random_id=m.random_id AND other.owner_id=$2
         LEFT JOIN receipts r ON r.owner_id=$2 AND r.peer=$1
         WHERE i.owner_id=$1 AND i.peer=$2 AND i.pts>$3 AND i.pts<$4"
    } else {
        member(&app.db, me, room(peer)?).await?;
        "SELECT p.id,p.sender,a.display_name name,p.body,p.sent_at,p.file_id,f.name filename,false seen
         FROM posts p JOIN accounts a ON a.id=p.sender LEFT JOIN files f ON f.id=p.file_id
         JOIN members m ON m.room=p.room AND m.member=$1 WHERE p.room=-($2::bigint) AND p.id>$3 AND p.id<$4"
    };
    let order = if q.after.is_some() { "ASC" } else { "DESC" };
    let mut items: Vec<Item> = sqlx::query_as(&format!("{query} ORDER BY 1 {order} LIMIT 101"))
        .bind(me)
        .bind(peer)
        .bind(after)
        .bind(before)
        .fetch_all(&app.db)
        .await?;
    let more = items.len() > 100;
    items.truncate(100);
    if q.after.is_none() {
        items.reverse()
    }
    Ok(Json(json!({"messages":items,"more":more})))
}
#[derive(Deserialize)]
pub struct Send {
    random_id: i64,
    body: String,
    file_id: Option<String>,
}
pub async fn send(
    State(app): State<Shared>,
    h: HeaderMap,
    Path(peer): Path<i64>,
    Json(msg): Json<Send>,
) -> Result<Json<Value>> {
    let (me, _) = authenticate(&app, &h).await?;
    if msg.body.trim().is_empty() || msg.body.contains('\0') || msg.body.chars().count() > 4096 {
        return Err(Error::Bad);
    }
    let mut tx = app.db.begin().await?;
    if let Some(f) = &msg.file_id {
        sqlx::query("SELECT 1 FROM files WHERE id=$1 AND uploader=$2")
            .bind(f)
            .bind(me)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Denied)?;
    }
    let id = if peer > 0 {
        rpc::send(
            &mut tx,
            me,
            peer,
            msg.random_id,
            &msg.body,
            msg.file_id.as_deref(),
        )
        .await?
        .0
    } else {
        let rid = room(peer)?;
        sqlx::query("SELECT id FROM accounts WHERE id=$1 AND enabled FOR UPDATE")
            .bind(me)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Denied)?;
        sqlx::query("SELECT r.id FROM rooms r JOIN members m ON r.id=m.room WHERE r.id=$1 AND m.member=$2 AND (NOT broadcast OR owner_id=$2) FOR UPDATE OF r")
            .bind(rid).bind(me).fetch_optional(&mut *tx).await?.ok_or(Error::Denied)?;
        let existing: Option<(i32, i64, String, Option<String>)> = sqlx::query_as(
            "SELECT id,room,body,file_id FROM posts WHERE sender=$1 AND random_id=$2",
        )
        .bind(me)
        .bind(msg.random_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((id, previous, body, file)) = existing {
            if previous != rid || body != msg.body || file != msg.file_id {
                return Err(Error::Bad);
            }
            id
        } else {
            rpc::quota(&mut tx, me).await?;
            sqlx::query_scalar("WITH next AS (UPDATE rooms SET last_id=last_id+1 WHERE id=$1 RETURNING last_id)
              INSERT INTO posts(room,id,sender,random_id,body,file_id) SELECT $1,last_id,$2,$3,$4,$5 FROM next RETURNING id")
              .bind(rid).bind(me).bind(msg.random_id).bind(msg.body).bind(msg.file_id).fetch_one(&mut *tx).await?
        }
    };
    tx.commit().await?;
    Ok(Json(json!({"id":id})))
}

#[derive(Deserialize)]
pub struct Mark {
    through: i32,
}
pub async fn mark(
    State(app): State<Shared>,
    h: HeaderMap,
    Path(peer): Path<i64>,
    Json(r): Json<Mark>,
) -> Result<Json<Value>> {
    let (me, _) = authenticate(&app, &h).await?;
    let mut tx = app.db.begin().await?;
    let (pts, count) = read(&mut tx, me, peer, r.through).await?;
    tx.commit().await?;
    Ok(Json(json!({"pts":pts,"pts_count":count})))
}
pub async fn read(db: &mut PgConnection, me: i64, peer: i64, through: i32) -> Result<(i32, i32)> {
    if through <= 0 || peer == 0 {
        return Err(Error::Bad);
    }
    if peer == me {
        // Saved Messages are always read. Never generate a second journal event.
        let pts = sqlx::query_scalar(
            "SELECT a.pts FROM accounts a JOIN inbox i ON i.owner_id=a.id
            WHERE a.id=$1 AND i.peer=$1 AND i.pts=$2",
        )
        .bind(me)
        .bind(through)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Bad)?;
        return Ok((pts, 0));
    }
    if peer < 0 {
        sqlx::query("SELECT 1 FROM members m JOIN rooms r ON m.room=r.id WHERE m.member=$1 AND r.id=$2 AND last_id>=$3")
          .bind(me).bind(room(peer)?).bind(through).fetch_optional(&mut *db).await?.ok_or(Error::Denied)?;
    } else {
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM accounts WHERE id IN ($1,$2) ORDER BY id FOR UPDATE",
        )
        .bind(me)
        .bind(peer)
        .fetch_all(&mut *db)
        .await?;
        if ids.len() != 2 {
            return Err(Error::Denied);
        }
        sqlx::query("SELECT 1 FROM inbox WHERE owner_id=$1 AND peer=$2 AND pts=$3")
            .bind(me)
            .bind(peer)
            .bind(through)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::Bad)?;
    }
    let changed = sqlx::query(
        "INSERT INTO receipts(owner_id,peer,through_id) VALUES($1,$2,$3)
          ON CONFLICT(owner_id,peer) DO UPDATE SET through_id=$3 WHERE receipts.through_id<$3",
    )
    .bind(me)
    .bind(peer)
    .bind(through)
    .execute(&mut *db)
    .await?
    .rows_affected();
    if peer < 0 {
        return Ok((0, 0));
    }
    if changed == 0 {
        return Ok((
            sqlx::query_scalar("SELECT pts FROM accounts WHERE id=$1")
                .bind(me)
                .fetch_one(db)
                .await?,
            0,
        ));
    }
    let pts=sqlx::query_scalar("WITH advanced AS (UPDATE accounts SET pts=pts+1 WHERE id IN ($1,$2) RETURNING id,pts),
          other AS (SELECT b.pts FROM inbox a JOIN inbox b USING(sender,random_id) WHERE a.owner_id=$1 AND a.pts=$3 AND b.owner_id=$2),
          journal AS (INSERT INTO read_updates(owner_id,peer,pts,outgoing,through_id)
          SELECT id,CASE WHEN id=$1 THEN $2 ELSE $1 END,pts,id=$2,
          CASE WHEN id=$1 THEN $3 ELSE (SELECT pts FROM other) END FROM advanced RETURNING owner_id,pts)
          SELECT pts FROM journal WHERE owner_id=$1").bind(me).bind(peer).bind(through).fetch_one(db).await?;
    Ok((pts, 1))
}

#[derive(Deserialize)]
pub struct Upload {
    name: String,
}
pub async fn upload(
    State(app): State<Shared>,
    h: HeaderMap,
    Query(file): Query<Upload>,
    request: axum::extract::Request,
) -> Result<Json<Value>> {
    let (me, _) = authenticate(&app, &h).await?;
    let _transfer = app.transfers.try_acquire().map_err(|_| Error::Busy)?;
    let store = app.files.as_ref().ok_or(Error::Busy)?;
    let data = axum::body::to_bytes(request.into_body(), 8 * 1024 * 1024)
        .await
        .map_err(|_| Error::Bad)?;
    if data.is_empty()
        || file.name.trim().is_empty()
        || file.name.len() > 240
        || file.name.contains(['/', '\\'])
        || file.name.chars().any(char::is_control)
    {
        return Err(Error::Bad);
    }
    let id = hex::encode(rand::random::<[u8; 24]>());
    let size = data.len() as i32;
    store
        .put(&id.as_str().into(), data.into())
        .await
        .map_err(|_| Error::Busy)?;
    sqlx::query("INSERT INTO files(id,uploader,name,size) VALUES($1,$2,$3,$4)")
        .bind(&id)
        .bind(me)
        .bind(file.name)
        .bind(size)
        .execute(&app.db)
        .await?;
    Ok(Json(json!({"file_id":id})))
}
pub async fn download(
    State(app): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<([(&'static str, &'static str); 2], Bytes)> {
    let (me, _) = authenticate(&app, &h).await?;
    let _transfer = app.transfers.try_acquire().map_err(|_| Error::Busy)?;
    let store = app.files.as_ref().ok_or(Error::Busy)?;
    sqlx::query("SELECT 1 FROM files WHERE id=$1 AND (uploader=$2 OR EXISTS(SELECT 1 FROM messages WHERE file_id=$1 AND recipient=$2)
        OR EXISTS(SELECT 1 FROM posts p JOIN members m ON m.room=p.room WHERE p.file_id=$1 AND m.member=$2))")
        .bind(&id).bind(me).fetch_optional(&app.db).await?.ok_or(Error::Denied)?;
    let data = store
        .get(&id.as_str().into())
        .await
        .map_err(|_| Error::Busy)?
        .bytes()
        .await
        .map_err(|_| Error::Busy)?;
    Ok((
        [
            ("content-type", "application/octet-stream"),
            ("content-disposition", "attachment"),
        ],
        data,
    ))
}
pub async fn logout(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>> {
    let (me, kid) = authenticate(&app, &h).await?;
    sqlx::query(
        "WITH gone AS (DELETE FROM devices WHERE key_id=$1 RETURNING owner_id)
        INSERT INTO audit(account_id,action) SELECT $2,'logout' FROM gone",
    )
    .bind(kid)
    .bind(me)
    .execute(&app.db)
    .await?;
    Ok(Json(json!({"ok":true})))
}
