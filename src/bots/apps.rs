//! Management operations are only available to enrolled human accounts.
use super::*;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    action: String,
    #[serde(default)]
    bot: i64,
    #[serde(default)]
    value: String,
}
pub async fn audit(
    db: &mut PgConnection,
    actor: i64,
    bot: i64,
    target: Option<i64>,
    action: &str,
) -> Result<()> {
    sqlx::query("INSERT INTO bot_audit(actor,bot,target,action) VALUES($1,$2,$3,$4)")
        .bind(actor)
        .bind(bot)
        .bind(target)
        .bind(action)
        .execute(db)
        .await?;
    Ok(())
}
fn token(id: i64) -> (String, Vec<u8>) {
    let key = format!("{id}:{}", hex::encode(rand::random::<[u8; 32]>()));
    let hash = Sha256::digest(key.as_bytes()).to_vec();
    (key, hash)
}

pub async fn execute(db: &mut PgConnection, me: i64, r: Request, community: bool) -> Result<Value> {
    let admin: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM app_admins WHERE account=$1)")
        .bind(me)
        .fetch_one(&mut *db)
        .await?;
    let id = r.bot;
    let action = r.action.as_str();
    if action == "list" {
        let mut items:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',b.id,'name',s.display_name,'owner',b.owner_id=$1 OR $3,
        'installed',p.installed,'pending',p.pending,'approval',p.approval,
        'scopes',concat_ws(' ',CASE WHEN p.files THEN 'Can exchange files.' END,CASE WHEN p.proactive THEN 'Can send notifications.' END),
        'status',CASE WHEN p.installed THEN 'Installed' WHEN p.pending THEN 'Pending approval' WHEN p.approval THEN 'Approval required' ELSE 'Bot' END)
        FROM app_permissions p JOIN bots b ON b.id=p.bot JOIN accounts s ON s.id=b.id
        WHERE p.account=$1 AND b.id>$2 ORDER BY b.id LIMIT 51")
        .bind(me).bind(id).bind(admin).fetch_all(&mut *db).await?;
        let more = items.len() > 50;
        items.truncate(50);
        if admin && id == 0 {
            let pending:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',x.bot,'name',s.display_name,'user',a.id,'requester',a.display_name,'status','Review · '||a.display_name)
            FROM app_access x JOIN accounts a ON a.id=x.account JOIN accounts s ON s.id=x.bot
            WHERE status='pending' AND a.issuer=(SELECT issuer FROM accounts WHERE id=$1) ORDER BY x.bot,x.account LIMIT 25")
            .bind(me).fetch_all(db).await?;
            items.splice(0..0, pending);
        }
        return Ok(json!({"items":items,"more":more,"register":community||admin}));
    }
    if action == "register" {
        if !community && !admin {
            return Err(Error::Denied);
        }
        let name = r.value.to_ascii_lowercase();
        if name.starts_with("member_")
            || !(5..=32).contains(&name.len())
            || !name.as_bytes()[0].is_ascii_lowercase()
            || !name.ends_with("bot")
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(Error::Bad);
        }
        crate::rpc::quota(db, me).await?;
        let used:bool=sqlx::query_scalar("SELECT (SELECT count(*) FROM bots WHERE owner_id=$1)>=10 OR EXISTS(SELECT FROM accounts WHERE lower(handle)=$2) OR EXISTS(SELECT FROM community_keys WHERE handle=$2)")
          .bind(me).bind(&name).fetch_one(&mut *db).await?;
        if used {
            return Err(Error::Bad);
        }
        let id:i64=sqlx::query_scalar("INSERT INTO accounts(id,issuer,subject,handle,display_name,job_title) OVERRIDING SYSTEM VALUE
          SELECT nextval('bot_ids'),issuer,$2,$3,$3,'Bot' FROM accounts WHERE id=$1 RETURNING id")
          .bind(me).bind(format!("bot:{}",hex::encode(rand::random::<[u8;24]>()))).bind(&name).fetch_one(&mut *db).await?;
        let (key, digest) = token(id);
        sqlx::query("INSERT INTO bots(id,owner_id,username,digest,approval,files) VALUES($1,$2,$3,$4,$5,$6)")
         .bind(id).bind(me).bind(name).bind(digest).bind(!community).bind(community).execute(&mut *db).await?;
        audit(db, me, id, None, action).await?;
        return Ok(json!({"id":id,"token":key}));
    }
    if action == "rotate" {
        let (key, digest) = token(id);
        sqlx::query("UPDATE bots SET digest=$3,webhook='',hook_secret='',last_error=NULL WHERE id=$1 AND (owner_id=$2 OR $4)
          AND EXISTS(SELECT FROM accounts a JOIN accounts s ON a.issuer=s.issuer WHERE a.id=$2 AND s.id=$1) RETURNING id")
        .bind(id).bind(me).bind(digest).bind(admin).fetch_optional(&mut *db).await?.ok_or(Error::Denied)?;
        wake(db, id).await?;
        audit(db, me, id, None, action).await?;
        return Ok(json!({"token":key}));
    }
    let review = matches!(action, "approve" | "reject");
    let target = if review && admin {
        r.value.parse::<i64>().map_err(|_| Error::Bad)?
    } else if review {
        return Err(Error::Denied);
    } else {
        me
    };
    sqlx::query("SELECT id FROM accounts WHERE id IN ($1,$2) ORDER BY id FOR UPDATE")
        .bind(target)
        .bind(id)
        .fetch_all(&mut *db)
        .await?;
    let (approval,installed,name):(bool,bool,String)=sqlx::query_as("SELECT p.approval,p.installed,s.display_name FROM app_permissions p JOIN accounts s ON s.id=p.bot WHERE p.bot=$1 AND p.account=$2 AND s.issuer=(SELECT issuer FROM accounts WHERE id=$3)")
      .bind(id).bind(target).bind(me).fetch_optional(&mut *db).await?.ok_or(Error::Denied)?;
    let state = match action {
        "approve" => "active",
        "reject" => "rejected",
        "stop" => "stopped",
        "install" if !installed && approval => "pending",
        "install" if !installed => "active",
        _ => return Err(Error::Bad),
    };
    if review {
        sqlx::query("UPDATE app_access SET status=$3 WHERE bot=$1 AND account=$2 AND status='pending' RETURNING account")
        .bind(id).bind(target).bind(state).fetch_optional(&mut *db).await?.ok_or(Error::Bad)?;
    } else {
        sqlx::query("INSERT INTO app_access VALUES($1,$2,$3) ON CONFLICT(bot,account) DO UPDATE SET status=excluded.status")
         .bind(id).bind(target).bind(state).execute(&mut *db).await?;
    }
    if state == "stopped" {
        sqlx::query("DELETE FROM bot_queue WHERE bot=$1 AND account=$2")
            .bind(id)
            .bind(target)
            .execute(&mut *db)
            .await?;
        sqlx::query("DELETE FROM bot_callbacks WHERE bot=$1 AND account=$2")
            .bind(id)
            .bind(target)
            .execute(&mut *db)
            .await?;
    }
    audit(db, me, id, Some(target), action).await?;
    if state == "active" && !review {
        crate::rpc::send(db, target, id, rand::random(), "/start", None, None).await?;
    }
    Ok(json!({"installed":state=="active","name":name,"status":state}))
}
