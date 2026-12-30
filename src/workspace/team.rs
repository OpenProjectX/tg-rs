//! Authenticated workspace operations. The outer encrypted RPC owns the transaction.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    action: String,
    #[serde(default)]
    peer: i64,
    #[serde(default)]
    user: i64,
    #[serde(default)]
    root: i32,
    #[serde(default)]
    q: String,
}

pub(super) async fn execute(
    db: &mut PgConnection,
    me: i64,
    r: Request,
    community: bool,
) -> Result<Value> {
    let action = r.action.as_str();
    let forbidden = Error::Rpc(403, "ACCESS_DENIED");
    if community
        && !matches!(
            action,
            "members" | "invite" | "add" | "remove" | "promote" | "demote"
        )
    {
        return Err(forbidden);
    }
    match action {
        "browse" => {
            let rows:Vec<(i64,String,String)>=sqlx::query_as("SELECT -r.id,r.title,parent.title FROM team_spaces s JOIN rooms r ON s.room=r.id JOIN rooms parent ON parent.id=s.parent JOIN accounts a ON a.id=r.owner_id WHERE s.listed AND a.issuer=(SELECT issuer FROM accounts WHERE id=$1) AND NOT EXISTS(SELECT FROM members WHERE room=r.id AND member=$1) ORDER BY r.id DESC LIMIT 500").bind(me).fetch_all(db).await?;
            return Ok(
                json!({"items":rows.into_iter().map(|(peer,name,body)|json!({ "peer":peer,"name":name,"body":body })).collect::<Vec<_>>() }),
            );
        }
        "threads" | "thread" | "mentions" | "follow" | "unfollow" | "reply" => {
            return activity(db, me, r).await;
        }
        _ => {}
    }
    let rid = room(if action == "join" { r.user } else { r.peer })?;
    // Serialize with post fanout and membership changes. Always lock the parent first.
    let parent: Option<i64> = sqlx::query_scalar("SELECT parent FROM team_spaces WHERE room=$1")
        .bind(rid)
        .fetch_optional(&mut *db)
        .await?
        .flatten();
    if let Some(id) = parent {
        sqlx::query("SELECT id FROM rooms WHERE id=$1 FOR UPDATE")
            .bind(id)
            .execute(&mut *db)
            .await?;
    }
    let (owner,manager,listed,is_space):(i64,Option<bool>,bool,bool)=sqlx::query_as("SELECT r.owner_id,m.manager,coalesce(s.listed,false),s.room IS NOT NULL FROM rooms r LEFT JOIN members m ON m.room=r.id AND m.member=$2 LEFT JOIN team_spaces s ON s.room=r.id JOIN accounts a ON a.id=r.owner_id WHERE r.id=$1 AND NOT r.broadcast AND a.issuer=(SELECT issuer FROM accounts WHERE id=$2) FOR UPDATE OF r").bind(rid).bind(me).fetch_optional(&mut *db).await?.ok_or(Error::Denied)?;
    if action == "join" {
        if !listed {
            return Err(forbidden);
        }
    } else {
        if manager.is_none() || (action != "members" && me != owner && manager != Some(true)) {
            return Err(forbidden);
        }
    }
    match action {
        "members" | "invite" => {
            let rows:Vec<(i64,String,String,String)>=sqlx::query_as("SELECT a.id,a.display_name,a.handle,CASE WHEN a.id=$3 THEN 'owner' WHEN m.manager THEN 'manager' ELSE 'member' END
 FROM accounts a LEFT JOIN members m ON m.member=a.id AND m.room=$1
 WHERE a.id<1000000000000 AND a.enabled AND a.directory_active AND a.issuer=(SELECT issuer FROM accounts WHERE id=$2)
 AND CASE WHEN $4 THEN m.member IS NULL AND (NOT $5 OR EXISTS(SELECT FROM personal_contacts WHERE owner_id=$2 AND contact=a.id))
 AND ($6::bigint IS NULL OR $7 OR EXISTS(SELECT FROM members WHERE room=$6 AND member=a.id))
 ELSE m.member IS NOT NULL END AND (strpos(lower(a.handle),lower($8))=1 OR strpos(lower(a.display_name),lower($8))=1)
 ORDER BY a.display_name,a.id LIMIT 500").bind(rid).bind(me).bind(owner).bind(action=="invite").bind(community).bind(parent).bind(listed).bind(r.q).fetch_all(db).await?;
            return Ok(
                json!({"items":rows.into_iter().map(|(id,name,handle,role)|json!({"id":id,"name":name,"handle":handle,"role":role})).collect::<Vec<_>>()}),
            );
        }
        "private" | "public" if is_space && parent.is_none() => {
            // A manager cannot become an irremovable owner of a child.
            let result = do_create(
                db,
                owner,
                Create {
                    title: r.q,
                    members: vec![me],
                    broadcast: false,
                },
            )
            .await?
            .0;
            let id = room(result["peer"].as_i64().ok_or(Error::Bad)?)?;
            if me != owner {
                sqlx::query("UPDATE members SET manager=true WHERE room=$1 AND member=$2")
                    .bind(id)
                    .bind(me)
                    .execute(&mut *db)
                    .await?;
            }
            sqlx::query("INSERT INTO team_spaces(room,parent,listed) VALUES($1,$2,$3)")
                .bind(id)
                .bind(rid)
                .bind(action == "public")
                .execute(db)
                .await?;
            return Ok(result);
        }
        "join" | "add" => {
            let target = if action == "join" { me } else { r.user };
            let n=sqlx::query("INSERT INTO members(room,member) SELECT $1,id FROM accounts WHERE id=$2 AND id<1000000000000 AND enabled AND directory_active AND issuer=(SELECT issuer FROM accounts WHERE id=$3)
 AND ($4::bigint IS NULL OR $5 OR EXISTS(SELECT FROM members WHERE room=$4 AND member=$2))
 AND (NOT $6 OR EXISTS(SELECT FROM personal_contacts WHERE owner_id=$3 AND contact=$2))
 AND (SELECT count(*) FROM members WHERE room=$1)<500 ON CONFLICT DO NOTHING")
 .bind(rid).bind(target).bind(me).bind(parent).bind(listed).bind(community).execute(db).await?.rows_affected();
            if n != 1 {
                return Err(forbidden);
            }
        }
        "promote" | "demote" if owner == me && r.user != owner => {
            if sqlx::query("UPDATE members SET manager=$3 WHERE room=$1 AND member=$2")
                .bind(rid)
                .bind(r.user)
                .bind(action == "promote")
                .execute(db)
                .await?
                .rows_affected()
                != 1
            {
                return Err(forbidden);
            }
        }
        "remove" if r.user != owner => {
            let child_owner:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM team_spaces s JOIN rooms c ON c.id=s.room WHERE s.parent=$1 AND c.owner_id=$2)").bind(rid).bind(r.user).fetch_one(&mut *db).await?;
            if child_owner {
                return Err(forbidden);
            }
            let n = sqlx::query(
                "DELETE FROM members WHERE room=$1 AND member=$2 AND (NOT manager OR $3)",
            )
            .bind(rid)
            .bind(r.user)
            .bind(owner == me)
            .execute(&mut *db)
            .await?
            .rows_affected();
            if n != 1 {
                return Err(forbidden);
            }
            sqlx::query("DELETE FROM members WHERE member=$2 AND room IN(SELECT room FROM team_spaces WHERE parent=$1)").bind(rid).bind(r.user).execute(db).await?;
        }
        _ => return Err(forbidden),
    }
    Ok(json!({"ok":true}))
}

async fn activity(db: &mut PgConnection, me: i64, r: Request) -> Result<Value> {
    let action = r.action.as_str();
    if matches!(action, "threads" | "mentions") {
        let rows:Vec<(i64,i32,String,String,i64)>=sqlx::query_as("WITH feed AS (
 SELECT -d.room peer,d.pts,r.title,p.body,coalesce(parent.pts,d.pts) root,
 count(*) FILTER(WHERE p.sender<>$1 AND d.pts>coalesce(t.seen,0)) OVER (PARTITION BY d.room,coalesce(parent.pts,d.pts)) unread
 FROM live_delivery d JOIN members m ON m.room=d.room AND m.member=$1
 JOIN accounts a ON a.id=$1 JOIN rooms r ON r.id=d.room JOIN posts p ON p.room=d.room AND p.id=d.post_id
 LEFT JOIN live_delivery parent ON parent.owner_id=$1 AND parent.room=d.room AND parent.post_id=p.reply_post
 LEFT JOIN thread_state t ON t.room=d.room AND t.member=$1 AND t.root=coalesce(p.reply_post,p.id)
 WHERE d.owner_id=$1 AND CASE WHEN $2 THEN p.sender<>$1 AND a.handle<>'' AND ('@'||lower(a.handle))=ANY(regexp_split_to_array(lower(p.body),'[^a-z0-9_@-]+'))
 ELSE coalesce(t.following,parent.pts IS NOT NULL) END)
 SELECT peer,root,title,left(body,240),unread FROM (SELECT DISTINCT ON(peer,root) * FROM feed ORDER BY peer,root,pts DESC) x ORDER BY pts DESC LIMIT 100")
 .bind(me).bind(action=="mentions").fetch_all(db).await?;
        return Ok(
            json!({"items":rows.into_iter().map(|(peer,root,name,body,unread)|json!({"peer":peer,"root":root,"name":name,"body":body,"unread":unread})).collect::<Vec<_>>()}),
        );
    }
    let rid = room(r.peer)?;
    member(db, me, rid).await?;
    let post: i32 = sqlx::query_scalar(
        "SELECT post_id FROM live_delivery WHERE owner_id=$1 AND room=$2 AND pts=$3",
    )
    .bind(me)
    .bind(rid)
    .bind(r.root)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Bad)?;
    if action == "reply" {
        return Ok(do_send(
            db,
            me,
            r.peer,
            Send {
                body: r.q,
                random_id: r.user,
                reply: Some(r.root),
                file_id: None,
            },
        )
        .await?
        .0);
    }
    let rows:Vec<(i32,String,String)>=sqlx::query_as("SELECT d.pts,a.display_name,p.body FROM live_delivery d JOIN posts p ON p.room=d.room AND p.id=d.post_id JOIN accounts a ON a.id=p.sender WHERE d.owner_id=$1 AND d.room=$2 AND (p.id=$3 OR p.reply_post=$3) ORDER BY d.pts DESC LIMIT 100").bind(me).bind(rid).bind(post).fetch_all(&mut *db).await?;
    let seen = rows.first().map_or(0, |v| v.0);
    let following:bool=sqlx::query_scalar("INSERT INTO thread_state(room,member,root,following,seen) VALUES($1,$2,$3,$4,$5)
 ON CONFLICT(room,member,root) DO UPDATE SET following=coalesce($4,thread_state.following),seen=greatest(thread_state.seen,$5)
 RETURNING coalesce(following,true)").bind(rid).bind(me).bind(post).bind((action!="thread").then_some(action=="follow")).bind(seen).fetch_one(db).await?;
    Ok(
        json!({"following":following,"items":rows.into_iter().rev().map(|(id,name,body)|json!({"id":id,"name":name,"body":body})).collect::<Vec<_>>()}),
    )
}
