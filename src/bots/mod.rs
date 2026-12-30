//! Private bot chats. Updates commit alongside inbox and pts changes.
pub mod apps;
mod delivery;
mod http;
pub mod operator;
use crate::{Error, Shared, now, rpc};
pub use delivery::worker;
pub use http::{api, download};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
type Result<T> = std::result::Result<T, Error>;
pub const FIRST: i64 = 1_000_000_000_000;

async fn user(db: &mut PgConnection, id: i64) -> Result<Value> {
    let (name, handle): (String, String) =
        sqlx::query_as("SELECT display_name,handle FROM accounts WHERE id=$1")
            .bind(id)
            .fetch_one(db)
            .await?;
    let mut u = json!({"id":id,"first_name":name,"is_bot":id>=FIRST});
    if !handle.is_empty() {
        u["username"] = json!(handle)
    }
    Ok(u)
}

async fn permission(db: &mut PgConnection, bot: i64, account: i64, files: bool) -> Result<()> {
    sqlx::query("SELECT FROM app_permissions WHERE bot=$1 AND account=$2 AND installed AND (NOT $3 OR files)")
    .bind(bot).bind(account).bind(files).fetch_optional(db).await?.ok_or(Error::Denied)?;
    Ok(())
}

async fn enqueue(db: &mut PgConnection, bot: i64, mut payload: Value) -> Result<()> {
    let kind = payload
        .as_object()
        .and_then(|o| o.keys().next())
        .ok_or(Error::Bad)?
        .clone();
    let account = payload[&kind]["from"]["id"].as_i64().ok_or(Error::Bad)?;
    let n: Option<i64> = sqlx::query_scalar(
        "UPDATE bots SET next_update=next_update+1 WHERE id=$1 AND (cardinality(allowed_updates)=0 OR $2=ANY(allowed_updates)) RETURNING next_update",
    )
    .bind(bot).bind(kind)
    .fetch_optional(&mut *db)
    .await?;
    let Some(n) = n else { return Ok(()) };
    payload["update_id"] = json!(n);
    sqlx::query("INSERT INTO bot_queue(bot,id,payload,account) VALUES($1,$2,$3,$4)")
        .bind(bot)
        .bind(n)
        .bind(payload)
        .bind(account)
        .execute(db)
        .await?;
    Ok(())
}

async fn message(db: &mut PgConnection, bot: i64, chat: i64, mid: i32) -> Result<Value> {
    let mut msg = message_fields(db, bot, chat, mid).await?;
    // Telegram includes the direct parent only. Resolve through this bot's visible inbox.
    let parent:Option<i32>=sqlx::query_scalar("SELECT parent.pts FROM live_inbox item JOIN messages m USING(sender,random_id)
       JOIN live_inbox parent ON parent.sender=m.reply_sender AND parent.random_id=m.reply_random
       WHERE item.owner_id=$1 AND item.peer=$2 AND item.pts=$3 AND parent.owner_id=$1 AND parent.peer=$2")
      .bind(bot).bind(chat).bind(mid).fetch_optional(&mut *db).await?;
    if let Some(id) = parent {
        msg["reply_to_message"] = message_fields(db, bot, chat, id).await?;
    }
    Ok(msg)
}

async fn message_fields(db: &mut PgConnection, bot: i64, chat: i64, mid: i32) -> Result<Value> {
    let (sender,date,body,edited,keyboard,file):(i64,i32,String,Option<i32>,Option<Value>,Option<String>)=sqlx::query_as(
        "SELECT m.sender,m.sent_at,m.body,m.edited,m.keyboard,m.file_id FROM live_inbox i JOIN messages m USING(sender,random_id) WHERE i.owner_id=$1 AND i.peer=$2 AND i.pts=$3")
        .bind(bot).bind(chat).bind(mid).fetch_optional(&mut *db).await?.ok_or(Error::Bad)?;
    let mut peer = user(db, chat).await?;
    peer.as_object_mut().unwrap().remove("is_bot");
    peer["type"] = json!("private");
    let mut msg = json!({"message_id":mid,"date":date,"from":user(db,sender).await?,"chat":peer});
    if let Some(f) = file {
        let (name, size, width, height): (String, i32, Option<i32>, Option<i32>) =
            sqlx::query_as("SELECT name,size,photo_width,photo_height FROM files WHERE id=$1")
                .bind(&f)
                .fetch_one(db)
                .await?;
        let mut doc = json!({"file_id":f,"file_unique_id":f,"file_size":size});
        if let (Some(w), Some(h)) = (width, height) {
            doc["width"] = json!(w);
            doc["height"] = json!(h);
            msg["photo"] = json!([doc]);
        } else {
            doc["file_name"] = json!(name);
            msg["document"] = doc;
        }
        if body != name {
            msg["caption"] = json!(body)
        }
    } else {
        if body.starts_with('/') {
            let len = body
                .split_whitespace()
                .next()
                .unwrap_or("")
                .encode_utf16()
                .count();
            msg["entities"] = json!([{"type":"bot_command","offset":0,"length":len}]);
        }
        msg["text"] = json!(body);
    }
    if let Some(date) = edited {
        msg["edit_date"] = json!(date)
    }
    if let Some(k) = keyboard {
        msg["reply_markup"] = k
    }
    Ok(msg)
}

pub async fn receive(
    db: &mut PgConnection,
    bot: i64,
    me: i64,
    random: i64,
    edit: bool,
) -> Result<()> {
    let (id,file):(i32,bool)=sqlx::query_as("SELECT i.pts,m.file_id IS NOT NULL FROM live_inbox i JOIN messages m USING(sender,random_id) WHERE i.owner_id=$1 AND i.sender=$2 AND i.random_id=$3")
      .bind(bot).bind(me).bind(random).fetch_one(&mut *db).await?;
    permission(db, bot, me, file).await?;
    let msg = message(db, bot, me, id).await?;
    enqueue(
        db,
        bot,
        if edit {
            json!({"edited_message":msg})
        } else {
            json!({"message":msg})
        },
    )
    .await
}

pub async fn callback(db: &mut PgConnection, me: i64, bot: i64, id: i32, data: &str) -> Result<()> {
    if bot < FIRST || data.is_empty() || data.len() > 64 {
        return Err(Error::Bad);
    }
    rpc::quota(db, me).await?;
    permission(db, bot, me, false).await?;
    let mid:i32=sqlx::query_scalar("SELECT b.pts FROM live_inbox i JOIN messages m USING(sender,random_id) JOIN live_inbox b USING(sender,random_id)
      WHERE i.owner_id=$1 AND i.sender=$2 AND i.pts=$3 AND b.owner_id=$2 AND EXISTS(
      SELECT FROM jsonb_array_elements(m.keyboard->'inline_keyboard') r,
      jsonb_array_elements(r) btn WHERE btn->>'callback_data'=$4) FOR SHARE OF m")
      .bind(me).bind(bot).bind(id).bind(data).fetch_optional(&mut *db).await?.ok_or(Error::Denied)?;
    // A button tap generates no inbox row to wake a long poll.
    wake(db, bot).await?;
    let key = hex::encode(rand::random::<[u8; 16]>());
    sqlx::query("INSERT INTO bot_callbacks(id,bot,account) VALUES($1,$2,$3)")
        .bind(&key)
        .bind(bot)
        .bind(me)
        .execute(&mut *db)
        .await?;
    let msg = message(db, bot, me, mid).await?;
    let payload = json!({"callback_query":{"id":key,"from":user(db,me).await?,"message":msg,"chat_instance":format!("{bot}:{me}"),"data":data}});
    enqueue(db, bot, payload).await
}

pub fn keyboard(v: &Value) -> Result<Option<Value>> {
    if v.is_null() {
        return Ok(None);
    }
    let rows = v["inline_keyboard"].as_array().ok_or(Error::Bad)?;
    if rows.is_empty() {
        return Ok(None);
    }
    if rows.len() > 12 || v.to_string().len() > 8192 {
        return Err(Error::Bad);
    }
    for row in rows {
        let buttons = row.as_array().ok_or(Error::Bad)?;
        if !(1..=8).contains(&buttons.len()) {
            return Err(Error::Bad);
        }
        for b in buttons {
            let label = b["text"].as_str().ok_or(Error::Bad)?;
            if label.is_empty() || label.len() > 128 || b.as_object().map(|o| o.len()) != Some(2) {
                return Err(Error::Bad);
            }
            match (b["callback_data"].as_str(), b["url"].as_str()) {
                (Some(s), None) if (1..=64).contains(&s.len()) => {}
                (None, Some(url))
                    if url.len() <= 1024
                        && reqwest::Url::parse(url).is_ok_and(|u| {
                            u.scheme() == "https"
                                && u.username().is_empty()
                                && u.password().is_none()
                        }) => {}
                _ => return Err(Error::Bad),
            }
        }
    }
    Ok(Some(v.clone()))
}

async fn wake(db: &mut PgConnection, bot: i64) -> Result<()> {
    sqlx::query("SELECT pg_notify('tg_inbox',$1)")
        .bind(bot.to_string())
        .execute(db)
        .await?;
    Ok(())
}
