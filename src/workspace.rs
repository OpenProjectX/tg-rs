//! HTTPS companion API for the Android enterprise account. Direct messages,
//! cursors, device lifetimes and account gates are shared with MTProto.
mod team;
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
use sqlx::PgConnection;
use std::env;
type Result<T> = std::result::Result<T, Error>;

pub async fn reserve_media(db: &mut PgConnection, owner: i64, size: i32) -> Result<()> {
    if env::var_os("TG_MEDIA_DIR").is_none() || env::var_os("TG_BUCKET").is_some() {
        return Ok(());
    }
    for (id, limit) in [(0, 16_i64 << 30), (owner, 512_i64 << 20)] {
        sqlx::query("INSERT INTO media_usage VALUES($1,$2) ON CONFLICT(owner_id) DO UPDATE SET used=media_usage.used+excluded.used WHERE media_usage.used+excluded.used<=$3 RETURNING owner_id")
        .bind(id).bind(i64::from(size)).bind(limit).fetch_optional(&mut *db).await?.ok_or(Error::Limit)?;
    }
    Ok(())
}

pub fn storage() -> anyhow::Result<Option<Box<dyn ObjectStore>>> {
    let Ok(bucket) = env::var("TG_BUCKET") else {
        if let Ok(dir) = env::var("TG_MEDIA_DIR") {
            return Ok(Some(Box::new(
                object_store::local::LocalFileSystem::new_with_prefix(dir)?,
            )));
        }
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
        crate::auth::Backend::Community => Ok(Json(json!({"auth":"community","files":files}))),
        crate::auth::Backend::Local => Err(Error::Denied),
        crate::auth::Backend::Ldap(_) => {
            let mut config = json!({"auth":"ldap","files":files});
            // Only the public Android SDK settings may be disclosed here.
            if let (Ok(id), Ok(key)) = (
                env::var("TG_ANDROID_APP_ID"),
                env::var("TG_ANDROID_API_KEY"),
            ) {
                config["firebase"] = json!({"app_id":id,"api_key":key});
            }
            Ok(Json(config))
        }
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
        WHERE token_hash=$1 AND a.issuer=$2 AND enabled AND directory_active AND a.generation=d.generation AND expires_at>clock_timestamp()")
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
    // Out-of-band invalidation only. Never tie up a DB connection or block the
    // ordered MTProto sequence while waiting for another device to write.
    if body.len() == 8 && body[..4] == 0x70b9dc02u32.to_le_bytes() {
        let pts = i32::from_le_bytes(body[4..].try_into().unwrap());
        if pts < 0 {
            return Err(Error::Bad);
        }
        let _wait = app.waiting.try_acquire().map_err(|_| Error::Busy)?;
        drop(_permit);
        app.hints.wait(&app.db, me, pts).await?;
        authenticate(&app, &h).await?;
        let head: i32 = sqlx::query_scalar("SELECT pts FROM accounts WHERE id=$1")
            .bind(me)
            .fetch_one(&app.db)
            .await?;
        return Ok((
            [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
            head.to_le_bytes().to_vec(),
        ));
    }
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
    Json(r): Json<Create>,
) -> Result<Json<Value>> {
    let (me, _) = authenticate(&app, &h).await?;
    let mut tx = app.db.begin().await?;
    let result = do_create(&mut tx, me, r).await?;
    tx.commit().await?;
    Ok(result)
}
async fn can_create(db: &mut PgConnection, me: i64) -> Result<bool> {
    sqlx::query_scalar("SELECT coalesce(p.allow_group_creation,true) FROM accounts a LEFT JOIN organization_policy p ON p.issuer=a.issuer WHERE a.id=$1 AND a.enabled AND a.directory_active")
        .bind(me).fetch_optional(db).await?.ok_or(Error::Denied)
}
async fn do_create(tx: &mut PgConnection, me: i64, mut r: Create) -> Result<Json<Value>> {
    if !can_create(tx, me).await? {
        return Err(Error::Rpc(403, "GROUP_CREATION_DISABLED"));
    }
    r.members.push(me);
    r.members.sort_unstable();
    r.members.dedup();
    if r.title.trim().is_empty()
        || r.title.chars().count() > 100
        || r.title.chars().any(char::is_control)
        || !(1..=500).contains(&r.members.len())
    {
        return Err(Error::Bad);
    }

    let found: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM accounts WHERE id=ANY($1) AND id<1000000000000 AND enabled AND directory_active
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

    Ok(Json(json!({"peer":-id,"participants":found.len()})))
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
               FROM live_inbox i JOIN messages m USING(sender,random_id)
               WHERE i.owner_id=$1 AND i.peer=a.id ORDER BY i.pts DESC LIMIT 1
           ) d ON true
           WHERE a.enabled AND a.directory_active AND a.issuer=(SELECT issuer FROM accounts WHERE id=$1)
           AND (a.issuer<>'opx:community' OR a.id=$1 OR d.pts IS NOT NULL OR EXISTS(SELECT 1 FROM personal_contacts WHERE owner_id=$1 AND contact=a.id))
           UNION ALL
           SELECT -r.id,r.title,CASE WHEN broadcast THEN 'channel' ELSE 'group' END,
               NOT r.broadcast OR r.owner_id=$1,r.last_id,left(post.body,160),post.sent_at,post.sender
           FROM rooms r JOIN members m ON m.room=r.id
           LEFT JOIN visible_posts post ON post.viewer=$1 AND post.room=r.id AND post.id=r.last_id WHERE m.member=$1
         ) SELECT p.*,coalesce(t.through_id,0) AS read,
           CASE WHEN p.peer<0 THEN
             (SELECT count(*)::int FROM visible_posts WHERE viewer=$1 AND room=-p.peer AND sender<>$1 AND id>coalesce(t.through_id,0))
           ELSE
             (SELECT count(*)::int FROM live_inbox i WHERE i.owner_id=$1 AND i.peer=p.peer
               AND i.sender<>$1 AND i.pts>coalesce(t.through_id,0))
           END unread
           FROM peers p LEFT JOIN receipts t ON t.peer=p.peer AND t.owner_id=$1
           ORDER BY p.sent_at DESC NULLS LAST,p.last DESC,(p.peer=$1) DESC,p.peer LIMIT 101 OFFSET $2")
         .bind(me).bind(page.after).fetch_all(&app.db).await?;
    let more = entries.len() > 100;
    entries.truncate(100);
    Ok(Json(json!({"user_id":me,"dialogs":entries,"more":more})))
}
async fn member(db: &mut PgConnection, me: i64, room: i64) -> Result<()> {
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
    let mut tx = app.db.begin().await?;
    let result = do_history(&mut tx, me, peer, q).await?;
    tx.commit().await?;
    Ok(result)
}
async fn do_history(tx: &mut PgConnection, me: i64, peer: i64, q: History) -> Result<Json<Value>> {
    let after = q.after.unwrap_or(0);
    let before = q.before.unwrap_or(i32::MAX);
    if after < 0 || before <= after {
        return Err(Error::Bad);
    }
    let query = if peer > 0 {
        "SELECT i.pts id,m.sender,a.display_name name,m.body,m.sent_at,m.file_id,f.name filename,
            ($1=$2 OR coalesce(other.pts<=r.through_id,false)) seen FROM live_inbox i JOIN messages m USING(sender,random_id)
         JOIN accounts a ON a.id=m.sender LEFT JOIN files f ON m.file_id=f.id
         LEFT JOIN inbox other ON other.sender=m.sender AND other.random_id=m.random_id AND other.owner_id=$2
         LEFT JOIN receipts r ON r.owner_id=$2 AND r.peer=$1
         WHERE i.owner_id=$1 AND i.peer=$2 AND i.pts>$3 AND i.pts<$4"
    } else {
        member(&mut *tx, me, room(peer)?).await?;
        "SELECT p.id,p.sender,a.display_name name,p.body,p.sent_at,p.file_id,f.name filename,false seen
         FROM visible_posts p JOIN accounts a ON a.id=p.sender LEFT JOIN files f ON f.id=p.file_id
         JOIN members m ON m.room=p.room AND m.member=$1 WHERE p.viewer=$1 AND p.room=-($2::bigint) AND p.id>$3 AND p.id<$4"
    };
    let order = if q.after.is_some() { "ASC" } else { "DESC" };
    let mut items: Vec<Item> = sqlx::query_as(&format!("{query} ORDER BY 1 {order} LIMIT 101"))
        .bind(me)
        .bind(peer)
        .bind(after)
        .bind(before)
        .fetch_all(&mut *tx)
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
    #[serde(skip)]
    reply: Option<i32>,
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
    let mut tx = app.db.begin().await?;
    let result = do_send(&mut tx, me, peer, msg).await?;
    tx.commit().await?;
    Ok(result)
}
async fn do_send(tx: &mut PgConnection, me: i64, peer: i64, msg: Send) -> Result<Json<Value>> {
    if msg.body.trim().is_empty() || msg.body.contains('\0') || msg.body.chars().count() > 4096 {
        return Err(Error::Bad);
    }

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
            &mut *tx,
            me,
            peer,
            msg.random_id,
            &msg.body,
            msg.file_id.as_deref(),
            None,
        )
        .await?
        .0
    } else {
        let rid = room(peer)?;
        let broadcast:bool=sqlx::query_scalar("SELECT r.broadcast FROM rooms r JOIN members m ON r.id=m.room WHERE r.id=$1 AND m.member=$2 AND (NOT broadcast OR owner_id=$2) FOR UPDATE OF r")
            .bind(rid).bind(me).fetch_optional(&mut *tx).await?.ok_or(Error::Denied)?;
        let accounts: Vec<i64> = sqlx::query_scalar(
            "SELECT a.id FROM accounts a JOIN members m ON m.member=a.id
            WHERE m.room=$1 AND a.enabled AND a.directory_active ORDER BY a.id FOR UPDATE OF a",
        )
        .bind(rid)
        .fetch_all(&mut *tx)
        .await?;
        if !accounts.contains(&me) {
            return Err(Error::Denied);
        }
        let reply: Option<i32> = if let Some(id) = msg.reply {
            Some(
                sqlx::query_scalar(
                    "SELECT post_id FROM live_delivery WHERE owner_id=$1 AND pts=$2 AND room=$3",
                )
                .bind(me)
                .bind(id)
                .bind(rid)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(Error::Bad)?,
            )
        } else {
            None
        };
        type ExistingPost = (i32, i64, String, Option<String>, Option<i32>);
        let existing: Option<ExistingPost> = sqlx::query_as(
            "SELECT id,room,coalesce(original_body,body),file_id,reply_post FROM posts WHERE sender=$1 AND random_id=$2",
        )
        .bind(me)
        .bind(msg.random_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((id, previous, body, file, prev_reply)) = existing {
            if prev_reply != reply || previous != rid || body != msg.body || file != msg.file_id {
                return Err(Error::Bad);
            }
            id
        } else {
            rpc::quota(&mut *tx, me).await?;
            let post:i32=sqlx::query_scalar("WITH next AS (UPDATE rooms SET last_id=last_id+1 WHERE id=$1 RETURNING last_id)
              INSERT INTO posts(room,id,sender,random_id,body,file_id,reply_post) SELECT $1,last_id,$2,$3,$4,$5,$6 FROM next RETURNING id")
              .bind(rid).bind(me).bind(msg.random_id).bind(msg.body).bind(msg.file_id).bind(reply).fetch_one(&mut *tx).await?;
            if !broadcast {
                sqlx::query("WITH advanced AS (UPDATE accounts SET pts=pts+1 WHERE id=ANY($1) RETURNING id,pts)
                INSERT INTO group_delivery SELECT id,pts,$2,$3 FROM advanced")
                    .bind(accounts).bind(rid).bind(post).execute(&mut *tx).await?;
            }
            post
        }
    };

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
        sqlx::query("SELECT 1 FROM live_inbox WHERE owner_id=$1 AND peer=$2 AND pts=$3")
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
        let point: Option<i32> = sqlx::query_scalar(
            "SELECT pts FROM live_delivery WHERE owner_id=$1 AND room=$2 AND post_id=$3",
        )
        .bind(me)
        .bind(room(peer)?)
        .bind(through)
        .fetch_optional(&mut *db)
        .await?;
        if let Some(id) = point
            && changed != 0
        {
            let pts = sqlx::query_scalar(
                "WITH advanced AS (UPDATE accounts SET pts=pts+1 WHERE id=$1 RETURNING pts)
                INSERT INTO group_reads SELECT $1,pts,$2,$3 FROM advanced RETURNING pts",
            )
            .bind(me)
            .bind(room(peer)?)
            .bind(id)
            .fetch_one(db)
            .await?;
            return Ok((pts, 1));
        }
        return Ok((
            sqlx::query_scalar("SELECT pts FROM accounts WHERE id=$1")
                .bind(me)
                .fetch_one(db)
                .await?,
            0,
        ));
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
          other AS (SELECT b.pts FROM live_inbox a JOIN inbox b USING(sender,random_id) WHERE a.owner_id=$1 AND a.pts=$3 AND b.owner_id=$2),
          journal AS (INSERT INTO read_updates(owner_id,peer,pts,outgoing,through_id)
          SELECT id,CASE WHEN id=$1 THEN $2 ELSE $1 END,pts,id=$2,
          CASE WHEN id=$1 THEN $3 ELSE (SELECT pts FROM other) END FROM advanced RETURNING owner_id,pts)
          SELECT pts FROM journal WHERE owner_id=$1").bind(me).bind(peer).bind(through).fetch_one(db).await?;
    Ok((pts, 1))
}

#[derive(Deserialize)]
pub struct Upload {
    name: String,
    compose: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    parts: Vec<String>,
    thumbnail: Option<String>,
}

#[derive(Deserialize)]
pub struct Segment {
    part: Option<usize>,
    preview: Option<bool>,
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
    if file.compose == Some(true) {
        if data.len() > 16384 {
            return Err(Error::Bad);
        }
        let manifest: Manifest = serde_json::from_slice(&data).map_err(|_| Error::Bad)?;
        if !(1..=128).contains(&manifest.parts.len()) {
            return Err(Error::Bad);
        }
        // Count every requested part, including repeats, and never grant access through
        // a manifest unless the uploader owns all source objects.
        let (count, size): (i64, i64) = sqlx::query_as(
            "SELECT count(*),coalesce(sum(f.size),0) FROM unnest($1::text[]) AS p(id)
             JOIN files f ON f.id=p.id WHERE f.uploader=$2 AND f.parts IS NULL",
        )
        .bind(&manifest.parts)
        .bind(me)
        .fetch_one(&app.db)
        .await?;
        if count != manifest.parts.len() as i64 || size > 134217728 {
            return Err(Error::Bad);
        }
        if let Some(ref preview) = manifest.thumbnail {
            sqlx::query("SELECT 1 FROM files WHERE uploader=$1 AND id=$2 AND parts IS NULL AND size<=131072")
                .bind(me).bind(preview).fetch_optional(&app.db).await?.ok_or(Error::Bad)?;
        }
        sqlx::query(
            "INSERT INTO files(id,uploader,name,size,parts,thumbnail) VALUES($1,$2,$3,$4,$5,$6)",
        )
        .bind(&id)
        .bind(me)
        .bind(file.name)
        .bind(size as i32)
        .bind(manifest.parts)
        .bind(manifest.thumbnail)
        .execute(&app.db)
        .await?;
        return Ok(Json(json!({"file_id":id})));
    }
    let size = data.len() as i32;
    let mut tx = app.db.begin().await?;
    reserve_media(&mut tx, me, size).await?;
    store
        .put(&id.as_str().into(), data.into())
        .await
        .map_err(|_| Error::Busy)?;
    sqlx::query("INSERT INTO files(id,uploader,name,size) VALUES($1,$2,$3,$4)")
        .bind(&id)
        .bind(me)
        .bind(file.name)
        .bind(size)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"file_id":id})))
}
pub async fn download(
    State(app): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(segment): Query<Segment>,
) -> Result<([(&'static str, &'static str); 2], Bytes)> {
    let (me, _) = authenticate(&app, &h).await?;
    let _transfer = app.transfers.try_acquire().map_err(|_| Error::Busy)?;
    let store = app.files.as_ref().ok_or(Error::Busy)?;
    let (parts,thumbnail):(Option<Vec<String>>,Option<String>)=
        sqlx::query_as("SELECT parts,thumbnail FROM files WHERE id=$1 AND (uploader=$2 OR EXISTS(SELECT 1 FROM messages JOIN live_inbox USING(sender,random_id) WHERE file_id=$1 AND owner_id=$2)
        OR EXISTS(SELECT 1 FROM visible_posts p WHERE p.file_id=$1 AND p.viewer=$2))")
        .bind(&id).bind(me).fetch_optional(&app.db).await?.ok_or(Error::Denied)?;
    let key = match (segment.preview.unwrap_or(false), segment.part, parts) {
        (true, None, _) => thumbnail.ok_or(Error::Bad)?,
        (false, None, None) => id,
        (false, Some(index), Some(list)) => list.get(index).cloned().ok_or(Error::Bad)?,
        _ => return Err(Error::Bad),
    };
    let data = store
        .get(&key.as_str().into())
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

// work.request#70b9dc01 data:string = DataJSON
// Only decoded inside an enrolled, authenticated session. No caller-supplied owner IDs.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Work {
    Apps(crate::bots::apps::Request),
    Team(team::Request),
    Contact {
        user: i64,
        remove: bool,
    },
    NewSpace {
        title: String,
        members: Vec<i64>,
    },
    Channel {
        parent: i64,
        title: String,
    },
    Threads,
    Thread {
        peer: i64,
        root: i32,
    },
    Mentions,
    Diagnostics,
    WakeReceived,
    Capabilities,
    Ntfy,
    Push {
        token: String,
    },
    People {
        #[serde(default)]
        q: String,
        #[serde(default)]
        after: i64,
        #[serde(default)]
        department: String,
    },
    Departments,
    Preview {
        peer: i64,
        message: i32,
    },
    Files {
        peer: i64,
    },
    Groups,
    Create {
        title: String,
        members: Vec<i64>,
    },
    History {
        peer: i64,
        before: Option<i32>,
        after: Option<i32>,
    },
    Send {
        peer: i64,
        body: String,
        random_id: i64,
        file_id: Option<String>,
    },
    Read {
        peer: i64,
        through: i32,
    },
    Search {
        q: String,
    },
}

pub async fn work(db: &mut PgConnection, me: i64, kid: i64, text: &str) -> Result<String> {
    if text.contains("\\u0000") {
        return Err(Error::Bad);
    }
    let query: Work = serde_json::from_str(text).map_err(|_| Error::Bad)?;
    let community = std::env::var("TG_PROFILE").as_deref() == Ok("community");
    if community
        && matches!(
            query,
            Work::NewSpace { .. }
                | Work::Channel { .. }
                | Work::Departments
                | Work::Threads
                | Work::Thread { .. }
                | Work::Mentions
        )
    {
        return Err(Error::Rpc(403, "FEATURE_DISABLED"));
    }
    let value = match query {
        Work::Apps(r) => crate::bots::apps::execute(db, me, r, community).await?,
        Work::Team(r) => team::execute(db, me, r, community).await?,
        Work::Contact { user, remove } => {
            if !community || user == me {
                return Err(Error::Bad);
            }
            if remove {
                sqlx::query("DELETE FROM personal_contacts WHERE owner_id=$1 AND contact=$2")
                    .bind(me)
                    .bind(user)
                    .execute(db)
                    .await?;
            } else {
                sqlx::query("INSERT INTO personal_contacts SELECT $1,id FROM accounts WHERE id=$2 AND issuer=$3 AND enabled AND directory_active ON CONFLICT DO NOTHING").bind(me).bind(user).bind(crate::platform::COMMUNITY).execute(db).await?;
            }
            json!({"ok":true})
        }
        Work::NewSpace { title, members } => {
            let result = do_create(
                db,
                me,
                Create {
                    title,
                    members,
                    broadcast: false,
                },
            )
            .await?
            .0;
            let peer = result["peer"].as_i64().ok_or(Error::Bad)?;
            sqlx::query("INSERT INTO team_spaces(room) VALUES($1)")
                .bind(-peer)
                .execute(db)
                .await?;
            result
        }
        Work::Channel { parent, title } => {
            let parent = room(parent)?;
            sqlx::query("SELECT id FROM rooms WHERE id=$1 AND owner_id=$2 FOR UPDATE")
                .bind(parent)
                .bind(me)
                .execute(&mut *db)
                .await?;
            let members:Vec<i64>=sqlx::query_scalar("SELECT m.member FROM team_spaces s JOIN rooms r ON r.id=s.room JOIN members m ON m.room=r.id WHERE s.room=$1 AND s.parent IS NULL AND r.owner_id=$2")
                .bind(parent).bind(me).fetch_all(&mut *db).await?;
            if members.is_empty() {
                return Err(Error::Rpc(403, "OWNER_REQUIRED"));
            }
            let result = do_create(
                db,
                me,
                Create {
                    title,
                    members,
                    broadcast: false,
                },
            )
            .await?
            .0;
            let peer = result["peer"].as_i64().ok_or(Error::Bad)?;
            sqlx::query("INSERT INTO team_spaces(room,parent) VALUES($1,$2)")
                .bind(-peer)
                .bind(parent)
                .execute(db)
                .await?;
            result
        }
        Work::Mentions | Work::Threads | Work::Thread { .. } => {
            #[derive(sqlx::FromRow, serde::Serialize)]
            struct Item {
                peer: i64,
                id: i32,
                name: String,
                body: String,
                root: i32,
            }
            let (mode, rid, root) = match query {
                Work::Thread { peer, root } if root > 0 => (2, room(peer)?, root),
                Work::Threads => (1, 0, 0),
                Work::Mentions => (0, 0, 0),
                _ => return Err(Error::Bad),
            };
            let items:Vec<Item>=sqlx::query_as(
             "SELECT -d.room peer,d.pts id,r.title name,left(p.body,240) body,coalesce(parent.pts,d.pts) root
              FROM live_delivery d JOIN members m ON m.room=d.room AND m.member=d.owner_id
              JOIN accounts a ON a.id=d.owner_id JOIN rooms r ON r.id=d.room
              JOIN posts p ON p.room=d.room AND p.id=d.post_id
              LEFT JOIN live_delivery parent ON parent.owner_id=d.owner_id AND parent.room=p.room AND parent.post_id=p.reply_post
              WHERE d.owner_id=$1 AND CASE $2::int
                WHEN 0 THEN p.sender<>$1 AND a.handle<>'' AND ('@'||lower(a.handle))=ANY(regexp_split_to_array(lower(p.body),'[^a-z0-9_@.-]+'))
                WHEN 1 THEN parent.pts IS NOT NULL
                ELSE d.room=$3 AND (parent.pts=$4 OR d.pts=$4) END
              ORDER BY d.pts DESC LIMIT 50")
              .bind(me).bind(mode).bind(rid).bind(root).fetch_all(db).await?;
            json!({"items":items})
        }
        Work::WakeReceived => {
            sqlx::query("UPDATE push_devices SET last_wake=clock_timestamp() WHERE device=$1 AND provider='ntfy'").bind(kid).execute(db).await?;
            json!({"ok":true})
        }
        Work::Diagnostics => {
            let row:Option<(String,i32,bool,Option<i64>)>=sqlx::query_as("SELECT provider,attempts,pending IS NOT NULL,extract(epoch FROM last_wake)::bigint FROM push_devices WHERE device=$1").bind(kid).fetch_optional(db).await?;
            let (provider, attempts, pending, last_wake) =
                row.unwrap_or(("none".to_owned(), 0, false, None));
            json!({"provider":provider,"attempts":attempts,"pending":pending,"last_wake":last_wake})
        }
        Work::Ntfy => {
            if env::var_os("TG_NTFY_URL").is_none() {
                return Err(Error::Rpc(503, "NTFY_DISABLED"));
            }
            let topic = format!("work-{}", hex::encode(rand::random::<[u8; 24]>()));
            sqlx::query(
                "INSERT INTO push_devices(device,token,provider) VALUES($1,$2,'ntfy')
              ON CONFLICT(device) DO UPDATE SET token=excluded.token,provider='ntfy',attempts=0
              WHERE push_devices.provider <> 'ntfy'",
            )
            .bind(kid)
            .bind(topic)
            .execute(db)
            .await?;
            json!({"ok":true})
        }
        Work::Push { token } => {
            if !(32..=4096).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(Error::Bad);
            }
            sqlx::query(
                "INSERT INTO push_devices(device,token) VALUES ($1,$2)
                ON CONFLICT(device) DO UPDATE SET token=excluded.token,provider='fcm',attempts=0
                WHERE push_devices.token<>excluded.token OR push_devices.provider<>'fcm'",
            )
            .bind(kid)
            .bind(token)
            .execute(db)
            .await?;
            json!({"ok":true})
        }
        Work::Capabilities => {
            json!({"ntfy":env::var_os("TG_NTFY_URL").is_some(),"firebase":env::var_os("TG_FCM_CREDENTIALS").is_some() && env::var_os("TG_ANDROID_APP_ID").is_some(),"bots":true,"people":true,"groups":true,"search":true,"create_groups":can_create(db,me).await?,
            "calls":false,"stories":false,"personal_contacts":community,"workspaces":!community,"threads":!community,"directory":!community,"diagnostics":true})
        }
        Work::People {
            q,
            after,
            department,
        } => {
            if after < 0 || q.len() > 256 || department.len() > 256 {
                return Err(Error::Bad);
            }
            #[derive(sqlx::FromRow, serde::Serialize)]
            struct Person {
                id: i64,
                name: String,
                handle: String,
                email: String,
                department: String,
                title: String,
            }
            let mut list:Vec<Person>=sqlx::query_as("SELECT id,display_name name,handle,work_email email,department,job_title title
              FROM accounts WHERE issuer=(SELECT issuer FROM accounts WHERE id=$1) AND enabled AND directory_active
              AND id<1000000000000 AND id<>$1 AND id>$2 AND strpos(lower(display_name||chr(10)||handle||chr(10)||work_email||chr(10)||department),lower($3))>0
              AND (NOT $5 OR ($3<>'' AND lower(handle)=lower($3)) OR EXISTS(SELECT 1 FROM personal_contacts c WHERE c.owner_id=$1 AND c.contact=accounts.id))
              AND ($4='' OR department=$4 OR starts_with(department,$4||'/')) ORDER BY id LIMIT 51")
              .bind(me).bind(after).bind(q.trim_start_matches('@')).bind(department).bind(community).fetch_all(db).await?;
            let more = list.len() > 50;
            list.truncate(50);
            json!({"items":list,"more":more})
        }
        Work::Preview { peer, message } => {
            let file: Option<String> = sqlx::query_scalar(
                "SELECT f.id FROM files f JOIN (
                   SELECT m.file_id FROM live_inbox i JOIN messages m USING(sender,random_id)
                   WHERE i.owner_id=$1 AND i.peer=$2 AND i.pts=$3
                   UNION ALL
                   SELECT p.file_id FROM live_delivery d JOIN posts p ON d.room=p.room AND d.post_id=p.id
                   JOIN members b ON b.room=d.room AND b.member=d.owner_id
                   WHERE d.owner_id=$1 AND -d.room=$2 AND d.pts=$3
                 ) visible ON visible.file_id=f.id WHERE f.thumbnail IS NOT NULL")
                 .bind(me).bind(peer).bind(message).fetch_optional(db).await?;
            json!({"file":file})
        }
        Work::Files { peer } => {
            #[derive(sqlx::FromRow, serde::Serialize)]
            struct File {
                id: String,
                name: String,
                size: i32,
                parts: i32,
            }
            let rows: Vec<File> = if peer > 0 {
                sqlx::query_as("SELECT f.id,f.name,f.size,coalesce(cardinality(f.parts),0) parts FROM live_inbox i JOIN messages m USING(sender,random_id) JOIN files f ON f.id=m.file_id WHERE i.owner_id=$1 AND i.peer=$2 ORDER BY i.pts DESC LIMIT 100")
                .bind(me).bind(peer).fetch_all(db).await?
            } else {
                sqlx::query_as("SELECT f.id,f.name,f.size,coalesce(cardinality(f.parts),0) parts FROM members b JOIN visible_posts p ON p.viewer=$1 AND p.room=b.room JOIN files f ON f.id=p.file_id WHERE b.member=$1 AND b.room=$2 ORDER BY p.id DESC LIMIT 100")
                .bind(me).bind(room(peer)?).fetch_all(db).await?
            };
            json!({"items":rows})
        }
        Work::Departments => {
            let items:Vec<String>=sqlx::query_scalar("SELECT DISTINCT department FROM accounts WHERE issuer=(SELECT issuer FROM accounts WHERE id=$1) AND enabled AND directory_active AND department<>'' ORDER BY department LIMIT 1000")
                .bind(me).fetch_all(db).await?;
            json!({"items":items})
        }
        Work::Create { title, members } => {
            do_create(
                db,
                me,
                Create {
                    title,
                    members,
                    broadcast: false,
                },
            )
            .await?
            .0
        }
        Work::History {
            peer,
            before,
            after,
        } => do_history(db, me, peer, History { before, after }).await?.0,
        Work::Send {
            peer,
            body,
            random_id,
            file_id,
        } => {
            do_send(
                db,
                me,
                peer,
                Send {
                    reply: None,
                    body,
                    random_id,
                    file_id,
                },
            )
            .await?
            .0
        }
        Work::Read { peer, through } => {
            let (pts, _) = read(db, me, peer, through).await?;
            json!({"pts":pts})
        }
        Work::Groups => {
            #[derive(sqlx::FromRow, serde::Serialize)]
            struct Group {
                peer: i64,
                title: String,
                last: i32,
                participants: i32,
                unread: i64,
                space: bool,
                parent: Option<i64>,
                owner: bool,
                manager: bool,
            }
            let items:Vec<Group>=sqlx::query_as("SELECT -r.id peer,r.title,r.last_id last,s.room IS NOT NULL space,-s.parent parent,r.owner_id=$1 AS owner,m.manager,(SELECT count(*)::int FROM members WHERE room=r.id) participants,
              (SELECT count(*) FROM visible_posts WHERE viewer=$1 AND room=r.id AND sender<>$1 AND id>coalesce(t.through_id,0)) unread
              FROM members m JOIN rooms r ON r.id=m.room LEFT JOIN team_spaces s ON s.room=r.id LEFT JOIN receipts t ON t.peer=-r.id AND t.owner_id=m.member
              WHERE m.member=$1 AND NOT r.broadcast ORDER BY unread DESC,r.id DESC LIMIT 500")
                .bind(me).fetch_all(db).await?;
            json!({"items":items})
        }
        Work::Search { q } => {
            if q.trim().is_empty() || q.len() > 256 {
                return Err(Error::Bad);
            }
            #[derive(sqlx::FromRow, serde::Serialize)]
            struct Hit {
                peer: i64,
                id: i32,
                name: String,
                body: String,
                sent_at: i32,
            }
            let items: Vec<Hit> = sqlx::query_as(
                "SELECT i.peer,i.pts id,a.display_name name,left(m.body,240) body,m.sent_at
                FROM live_inbox i JOIN messages m USING(sender,random_id) JOIN accounts a ON a.id=i.peer
                WHERE i.owner_id=$1 AND strpos(lower(m.body),lower($2))>0
                UNION ALL SELECT -p.room,d.pts,r.title,left(p.body,240),p.sent_at FROM posts p JOIN live_delivery d ON d.room=p.room AND d.post_id=p.id AND d.owner_id=$1
                JOIN members g ON g.room=p.room JOIN rooms r ON r.id=p.room
                WHERE g.member=$1 AND NOT r.broadcast AND strpos(lower(p.body),lower($2))>0
                ORDER BY sent_at DESC,id DESC LIMIT 50",
            )
            .bind(me)
            .bind(q)
            .fetch_all(db)
            .await?;
            json!({"items":items})
        }
    };
    Ok(value.to_string())
}

pub async fn group_send(
    db: &mut PgConnection,
    me: i64,
    peer: i64,
    random_id: i64,
    body: String,
    reply: Option<i32>,
) -> Result<(i32, i32)> {
    let rid = room(peer)?;
    sqlx::query("SELECT id FROM rooms WHERE id=$1 AND NOT broadcast")
        .bind(rid)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Bad)?;
    let result = do_send(
        db,
        me,
        peer,
        Send {
            reply,
            body,
            random_id,
            file_id: None,
        },
    )
    .await?;
    Ok(sqlx::query_as("SELECT g.pts,p.sent_at FROM group_delivery g JOIN posts p ON p.room=g.room AND p.id=g.post_id
    WHERE g.owner_id=$1 AND g.room=$2 AND g.post_id=$3").bind(me).bind(rid).bind(result.0["id"].as_i64().ok_or(Error::Bad)? as i32).fetch_one(db).await?)
}
