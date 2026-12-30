use super::*;
use axum::{
    Json,
    body::Bytes,
    extract::{FromRequest, Multipart, Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use object_store::ObjectStoreExt;

pub async fn identity(db: &mut PgConnection, digest: &[u8], issuer: &str) -> Result<(i64, String)> {
    sqlx::query_as("SELECT b.id,b.webhook FROM bots b JOIN accounts s ON s.id=b.id JOIN accounts a ON a.id=b.owner_id
        WHERE b.digest=$1 AND s.issuer=$2 AND a.issuer=$2 AND b.active AND s.enabled AND a.enabled AND a.directory_active")
        .bind(digest).bind(issuer).fetch_optional(db).await?.ok_or(Error::Rpc(401,"Unauthorized"))
}
fn hash(path: &str) -> Result<Vec<u8>> {
    let token = path
        .strip_prefix("bot")
        .filter(|t| t.len() <= 128 && t.contains(':'))
        .ok_or(Error::Rpc(404, "Not Found"))?;
    Ok(Sha256::digest(token.as_bytes()).to_vec())
}
fn number(x: &Value) -> Result<i64> {
    x.as_i64()
        .or_else(|| x.as_str()?.parse().ok())
        .ok_or(Error::Bad)
}
pub fn optional(v: &Value, name: &str, default: i64) -> Result<i64> {
    if v[name].is_null() {
        Ok(default)
    } else {
        number(&v[name])
    }
}
fn error(e: Error) -> Response {
    let (code, description) = match e {
        Error::Rpc(420, _) | Error::Limit => (429, "Too Many Requests: retry after 60"),
        Error::Rpc(c, s) => (c, s),
        Error::Busy => (503, "Service Unavailable"),
        Error::Denied => (403, "Forbidden: bot access denied"),
        Error::Bad => (400, "Bad Request: invalid parameters"),
    };
    let mut body = json!({"ok":false,"error_code":code,"description":description});
    if code == 429 {
        body["parameters"] = json!({"retry_after":60})
    }
    (
        StatusCode::from_u16(code as u16).unwrap_or(StatusCode::BAD_REQUEST),
        Json(body),
    )
        .into_response()
}

struct Upload {
    field: String,
    name: String,
    data: Bytes,
}
fn form(data: &[u8]) -> Result<Value> {
    let fields: std::collections::BTreeMap<String, String> =
        serde_urlencoded::from_bytes(data).map_err(|_| Error::Bad)?;
    Ok(json!(fields))
}
async fn parse(req: Request) -> Result<(Value, Option<Upload>)> {
    let mut v = form(req.uri().query().unwrap_or("").as_bytes())?;
    let mut file = None;
    let mime = req
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if mime.starts_with("multipart/form-data") {
        let mut parts = Multipart::from_request(req, &())
            .await
            .map_err(|_| Error::Bad)?;
        let mut count = 0;
        while let Some(part) = parts.next_field().await.map_err(|_| Error::Bad)? {
            count += 1;
            if count > 40 {
                return Err(Error::Bad);
            }
            let field = part.name().ok_or(Error::Bad)?.to_owned();
            if let Some(name) = part.file_name() {
                if file.is_some()
                    || name.is_empty()
                    || name.len() > 240
                    || name.contains(['/', '\\'])
                    || name.chars().any(char::is_control)
                {
                    return Err(Error::Bad);
                }
                let name = name.to_owned();
                let data = part.bytes().await.map_err(|_| Error::Bad)?;
                if data.is_empty() || data.len() > 8 * 1024 * 1024 {
                    return Err(Error::Bad);
                }
                file = Some(Upload { field, name, data });
            } else {
                let text = part.text().await.map_err(|_| Error::Bad)?;
                if text.len() > 32768 {
                    return Err(Error::Bad);
                }
                v[field] = json!(text);
            }
        }
    } else {
        let body = axum::body::to_bytes(req.into_body(), 65536)
            .await
            .map_err(|_| Error::Bad)?;
        if !body.is_empty() {
            let data = if mime.starts_with("application/json") {
                serde_json::from_slice::<Value>(&body).map_err(|_| Error::Bad)?
            } else {
                form(&body)?
            };
            v.as_object_mut()
                .unwrap()
                .extend(data.as_object().ok_or(Error::Bad)?.clone());
        }
    }
    for name in ["reply_markup", "reply_parameters", "allowed_updates"] {
        if let Some(text) = v[name].as_str() {
            v[name] = serde_json::from_str(text).map_err(|_| Error::Bad)?
        }
    }
    if v.to_string().contains("\\u0000") {
        return Err(Error::Bad);
    }
    Ok((v, file))
}

pub async fn api(
    State(app): State<Shared>,
    Path((path, method)): Path<(String, String)>,
    req: Request,
) -> Response {
    match run(app, &path, &method.to_ascii_lowercase(), req).await {
        Ok(v) => Json(json!({"ok":true,"result":v})).into_response(),
        Err(e) => error(e),
    }
}
async fn run(app: Shared, path: &str, method: &str, req: Request) -> Result<Value> {
    let digest = hash(path)?;
    let _permit = app.slots.try_acquire().map_err(|_| Error::Limit)?;
    let mut conn = app.db.acquire().await?;
    identity(&mut conn, &digest, app.idp.issuer()).await?;
    drop(conn);
    let _transfer = if matches!(method, "sendphoto" | "senddocument")
        || req
            .headers()
            .get("content-type")
            .is_some_and(|h| h.as_bytes().starts_with(b"multipart/"))
    {
        Some(app.transfers.try_acquire().map_err(|_| Error::Limit)?)
    } else {
        None
    };
    let (v, file) = parse(req).await?;
    if file.is_some() && !matches!(method, "sendphoto" | "senddocument") {
        return Err(Error::Bad);
    }
    if method == "getupdates" {
        drop(_permit);
        return delivery::poll(&app, &digest, &v).await;
    }
    let mut tx = app.db.begin().await?;
    let db = &mut *tx;
    let (bot, url) = identity(db, &digest, app.idp.issuer()).await?;
    let result = match method {
        "getme" => {
            let mut u = user(db, bot).await?;
            for key in [
                "can_join_groups",
                "can_read_all_group_messages",
                "supports_inline_queries",
                "can_connect_to_business",
                "has_main_web_app",
            ] {
                u[key] = json!(false)
            }
            u
        }
        "setwebhook" | "deletewebhook" => {
            delivery::configure(db, bot, &v, method == "deletewebhook").await?
        }
        "getwebhookinfo" => {
            let (count,last):(i64,Option<i64>)=sqlx::query_as("SELECT (SELECT count(*) FROM eligible_updates WHERE bot=id_ref.id),last_error FROM bots id_ref WHERE id=$1").bind(bot).fetch_one(db).await?;
            let mut info = json!({"url":url,"has_custom_certificate":false,"pending_update_count":count,"max_connections":1});
            if let Some(date) = last {
                info["last_error_date"] = json!(date);
                info["last_error_message"] = json!("Webhook delivery failed")
            }
            info
        }
        "getfile" => file_info(db, bot, v["file_id"].as_str().ok_or(Error::Bad)?).await?,
        "sendmessage" | "sendphoto" | "senddocument" => {
            send(&app, db, bot, method, &v, file).await?
        }
        "editmessagetext" | "editmessagereplymarkup" | "editmessagecaption" => {
            edit(db, bot, method, &v).await?
        }
        "answercallbackquery" => {
            let id = v["callback_query_id"].as_str().ok_or(Error::Bad)?;
            let chat:i64=sqlx::query_scalar("UPDATE bot_callbacks SET answered=true WHERE bot=$1 AND id=$2 AND NOT answered AND created>now()-interval '60 seconds' RETURNING account")
              .bind(bot).bind(id).fetch_optional(&mut *db).await?.ok_or(Error::Bad)?;
            permission(db, bot, chat, false).await?;
            if let Some(text) = v["text"].as_str().filter(|s| !s.is_empty()) {
                if text.chars().count() > 200 {
                    return Err(Error::Bad);
                }
                rpc::send(db, bot, chat, rand::random(), text, None, None).await?;
            }
            apps::audit(db, bot, bot, Some(chat), "answerCallbackQuery").await?;
            json!(true)
        }
        _ => return Err(Error::Rpc(404, "Not Found")),
    };
    // If rotation or revocation won the race, roll back the operation.
    sqlx::query("SELECT FROM bots WHERE id=$1 AND digest=$2 AND active FOR SHARE")
        .bind(bot)
        .bind(&digest)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Rpc(401, "Unauthorized"))?;
    tx.commit().await?;
    Ok(result)
}

async fn file_info(db: &mut PgConnection, bot: i64, id: &str) -> Result<Value> {
    let size:i32=sqlx::query_scalar("SELECT f.size FROM files f JOIN messages m ON m.file_id=f.id JOIN live_inbox i USING(sender,random_id)
       JOIN app_permissions p ON p.bot=i.owner_id AND p.account=i.peer
       WHERE f.id=$1 AND i.owner_id=$2 AND p.installed AND p.files AND f.size<=20971520 LIMIT 1")
       .bind(id).bind(bot).fetch_optional(db).await?.ok_or(Error::Denied)?;
    Ok(json!({"file_id":id,"file_unique_id":id,"file_size":size,"file_path":id}))
}
pub async fn download(
    State(app): State<Shared>,
    Path((path, id)): Path<(String, String)>,
) -> Response {
    async fn get(app: &Shared, path: &str, id: &str) -> Result<Bytes> {
        let _permit = app.transfers.try_acquire().map_err(|_| Error::Limit)?;
        let mut db = app.db.acquire().await?;
        let (bot, _) = identity(&mut db, &hash(path)?, app.idp.issuer()).await?;
        file_info(&mut db, bot, id).await?;
        let keys: Vec<String> =
            sqlx::query_scalar("SELECT coalesce(parts,ARRAY[id]) FROM files WHERE id=$1")
                .bind(id)
                .fetch_one(&mut *db)
                .await?;
        drop(db);
        let store = app.files.as_ref().ok_or(Error::Busy)?;
        let mut content = Vec::new();
        for key in keys {
            let data = store
                .get(&key.as_str().into())
                .await
                .map_err(|_| Error::Busy)?
                .bytes()
                .await
                .map_err(|_| Error::Busy)?;
            if content.len() + data.len() > 20 * 1024 * 1024 {
                return Err(Error::Bad);
            }
            content.extend_from_slice(&data);
        }
        Ok(Bytes::from(content))
    }
    match get(&app, &path, &id).await {
        Ok(b) => (
            [
                ("content-type", "application/octet-stream"),
                ("content-disposition", "attachment"),
                ("x-content-type-options", "nosniff"),
            ],
            b,
        )
            .into_response(),
        Err(e) => error(e),
    }
}
async fn send(
    app: &Shared,
    db: &mut PgConnection,
    bot: i64,
    method: &str,
    v: &Value,
    file: Option<Upload>,
) -> Result<Value> {
    let chat = number(&v["chat_id"])?;
    let media = method != "sendmessage";
    let markup = keyboard(&v["reply_markup"])?;
    let reply = if let Some(id) = v["reply_parameters"]
        .get("message_id")
        .or_else(|| v.get("reply_to_message_id"))
    {
        Some(i32::try_from(number(id)?).map_err(|_| Error::Bad)?)
    } else {
        None
    };
    sqlx::query("SELECT id FROM accounts WHERE id IN ($1,$2) ORDER BY id FOR UPDATE")
        .bind(bot)
        .bind(chat)
        .fetch_all(&mut *db)
        .await?;
    permission(db, bot, chat, media).await?;
    sqlx::query("SELECT FROM bots WHERE id=$1 AND (proactive OR EXISTS(SELECT FROM inbox WHERE owner_id=$1 AND sender=$2))")
        .bind(bot).bind(chat).fetch_optional(&mut *db).await?.ok_or(Error::Denied)?;
    let mut fid = None;
    let mut pending = None;
    let body = if media {
        let photo = method == "sendphoto";
        let field = if photo { "photo" } else { "document" };
        let name = if let Some(upload) = file {
            if upload.field != field && v[field] != format!("attach://{}", upload.field) {
                return Err(Error::Bad);
            }
            let size = if photo {
                let dim = imagesize::blob_size(&upload.data).map_err(|_| Error::Bad)?;
                if dim.width == 0
                    || dim.height == 0
                    || dim.width > 10000
                    || dim.height > 10000
                    || dim.width + dim.height > 10000
                {
                    return Err(Error::Bad);
                }
                Some((dim.width as i32, dim.height as i32))
            } else {
                None
            };
            crate::workspace::reserve_media(db, bot, upload.data.len() as i32).await?;
            let key = hex::encode(rand::random::<[u8; 24]>());
            sqlx::query("INSERT INTO files(id,uploader,name,size,photo_width,photo_height) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(&key).bind(bot).bind(&upload.name).bind(upload.data.len() as i32).bind(size.map(|d|d.0)).bind(size.map(|d|d.1)).execute(&mut *db).await?;
            pending = Some((key.clone(), upload.data));
            fid = Some(key);
            upload.name
        } else {
            let id = v[field].as_str().ok_or(Error::Bad)?;
            file_info(db, bot, id).await?;
            let name: String = sqlx::query_scalar(
                "SELECT name FROM files WHERE id=$1 AND (photo_width IS NOT NULL)=$2",
            )
            .bind(id)
            .bind(photo)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::Bad)?;
            fid = Some(id.to_owned());
            name
        };
        let caption = v["caption"].as_str().unwrap_or_default();
        if caption.chars().count() > 1024 {
            return Err(Error::Bad);
        }
        if caption.is_empty() {
            name
        } else {
            caption.to_owned()
        }
    } else {
        v["text"].as_str().ok_or(Error::Bad)?.to_owned()
    };
    let random = rand::random();
    let (mid, _) = rpc::send(db, bot, chat, random, &body, fid.as_deref(), reply).await?;
    if markup.is_some() {
        sqlx::query("UPDATE messages SET keyboard=$3 WHERE sender=$1 AND random_id=$2")
            .bind(bot)
            .bind(random)
            .bind(markup)
            .execute(&mut *db)
            .await?;
    }
    apps::audit(db, bot, bot, Some(chat), method).await?;
    let result = message(db, bot, chat, mid).await?;
    if let Some((key, data)) = pending {
        let store = app
            .files
            .as_ref()
            .ok_or(Error::Rpc(400, "Bad Request: file storage disabled"))?;
        tokio::time::timeout(
            std::time::Duration::from_secs(6),
            store.put(&key.as_str().into(), data.into()),
        )
        .await
        .map_err(|_| Error::Busy)?
        .map_err(|_| Error::Busy)?;
    }
    Ok(result)
}

async fn edit(db: &mut PgConnection, bot: i64, method: &str, v: &Value) -> Result<Value> {
    let chat = number(&v["chat_id"])?;
    let id = i32::try_from(number(&v["message_id"])?).map_err(|_| Error::Bad)?;
    let markup = keyboard(&v["reply_markup"])?;
    sqlx::query("SELECT id FROM accounts WHERE id IN ($1,$2) ORDER BY id FOR UPDATE")
        .bind(bot)
        .bind(chat)
        .fetch_all(&mut *db)
        .await?;
    permission(db, bot, chat, method == "editmessagecaption").await?;
    let text = match method {
        "editmessagetext" => Some(v["text"].as_str().ok_or(Error::Bad)?),
        "editmessagecaption" => Some(v["caption"].as_str().ok_or(Error::Bad)?),
        _ => None,
    };
    if text.is_some_and(|s| {
        s.trim().is_empty()
            || s.chars().count()
                > if method == "editmessagecaption" {
                    1024
                } else {
                    4096
                }
    }) {
        return Err(Error::Bad);
    }
    rpc::quota(db, bot).await?;
    let random:i64=sqlx::query_scalar("UPDATE messages m SET original_body=coalesce(original_body,body),body=coalesce($4,body),keyboard=$5,edited=$6
       FROM live_inbox i WHERE m.sender=$1 AND i.owner_id=$1 AND i.sender=m.sender AND i.random_id=m.random_id AND i.peer=$2 AND i.pts=$3
       AND ($7 OR (m.file_id IS NOT NULL)=$8) RETURNING m.random_id")
       .bind(bot).bind(chat).bind(id).bind(text).bind(markup).bind(now() as i32).bind(method=="editmessagereplymarkup").bind(method=="editmessagecaption")
       .fetch_optional(&mut *db).await?.ok_or(Error::Bad)?;
    sqlx::query("WITH advanced AS (UPDATE accounts SET pts=pts+1 WHERE id IN ($1,$2) RETURNING id,pts)
        INSERT INTO message_changes SELECT a.id,a.pts,i.pts FROM advanced a JOIN inbox i ON a.id=i.owner_id WHERE i.sender=$1 AND i.random_id=$3")
        .bind(bot).bind(chat).bind(random).execute(&mut *db).await?;
    apps::audit(db, bot, bot, Some(chat), method).await?;
    message(db, bot, chat, id).await
}
