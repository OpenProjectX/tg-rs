//! Database-owner CLI. No public admin endpoint or runtime policy grants.
use super::*;
use anyhow::{Result, ensure};

pub async fn apply(db: &PgPool, args: &[String]) -> Result<()> {
    let [action, id, params @ ..] = args else {
        anyhow::bail!("expected app-policy ACTION ID ...")
    };
    let id: i64 = id.parse()?;
    let mut tx = db.begin().await?;
    if action == "admin" {
        ensure!(
            matches!(params,[v] if v=="grant"||v=="revoke"),
            "grant or revoke"
        );
        if params[0] == "grant" {
            sqlx::query("INSERT INTO app_admins SELECT id FROM accounts WHERE id=$1 AND id<1000000000000 AND enabled AND directory_active AND issuer<>'opx:community' RETURNING account")
             .bind(id).fetch_one(&mut *tx).await?;
        } else {
            sqlx::query("DELETE FROM app_admins WHERE account=$1 RETURNING account")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO audit(account_id,action) VALUES($1,$2)")
            .bind(id)
            .bind(format!("app_admin_{}", params[0]))
            .execute(&mut *tx)
            .await?;
    } else {
        let owner: i64 = sqlx::query_scalar("SELECT owner_id FROM bots WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let mut target = None;
        let mut event = format!("operator_{action}");
        match (action.as_str(), params) {
            ("scopes", [policy, files, push]) => {
                ensure!(
                    matches!(policy.as_str(), "approval" | "consent")
                        && matches!(files.as_str(), "files" | "text")
                        && matches!(push.as_str(), "proactive" | "reply"),
                    "expected approval|consent files|text proactive|reply"
                );
                sqlx::query("UPDATE bots SET approval=$2,files=$3,proactive=$4 WHERE id=$1")
                    .bind(id)
                    .bind(policy == "approval")
                    .bind(files == "files")
                    .bind(push == "proactive")
                    .execute(&mut *tx)
                    .await?;
                event.push_str(&format!(" {policy} {files} {push}"));
            }
            ("group", [mode, dn]) => {
                ensure!(
                    !dn.is_empty()
                        && dn.len() <= 1024
                        && matches!(mode.as_str(), "auto" | "listed"),
                    "expected auto|listed and exact memberOf DN"
                );
                sqlx::query("INSERT INTO app_policy VALUES($1,$2,$3) ON CONFLICT(bot,group_dn) DO UPDATE SET auto_install=excluded.auto_install")
                 .bind(id).bind(dn).bind(mode=="auto").execute(&mut *tx).await?;
                event.push_str(&format!(" {mode} {dn}"));
            }
            ("ungroup", [dn]) => {
                let n: i64 = sqlx::query_scalar("SELECT count(*) FROM app_policy WHERE bot=$1")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?;
                ensure!(
                    n > 1,
                    "refusing to remove last group and broaden access, use unrestrict explicitly"
                );
                sqlx::query("DELETE FROM app_policy WHERE bot=$1 AND group_dn=$2 RETURNING bot")
                    .bind(id)
                    .bind(dn)
                    .fetch_one(&mut *tx)
                    .await?;
                event.push_str(&format!(" {dn}"));
            }
            ("unrestrict", []) => {
                sqlx::query("DELETE FROM app_policy WHERE bot=$1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            ("install" | "remove", [user]) => {
                let uid: i64 = user.parse()?;
                sqlx::query("INSERT INTO app_access SELECT bot,account,$3 FROM app_permissions WHERE bot=$1 AND account=$2 ON CONFLICT(bot,account) DO UPDATE SET status=excluded.status RETURNING account")
                  .bind(id).bind(uid).bind(if action=="install"{"active"}else{"stopped"}).fetch_one(&mut *tx).await?;
                target = Some(uid);
                if action == "remove" {
                    sqlx::query("DELETE FROM bot_queue WHERE bot=$1 AND account=$2")
                        .bind(id)
                        .bind(uid)
                        .execute(&mut *tx)
                        .await?;
                }
            }
            ("enable" | "disable", []) => {
                sqlx::query("UPDATE bots SET active=$2 WHERE id=$1")
                    .bind(id)
                    .bind(action == "enable")
                    .execute(&mut *tx)
                    .await?;
            }
            ("allow-webhook", [url]) => {
                let parsed = reqwest::Url::parse(url)?;
                ensure!(
                    parsed.scheme() == "https"
                        && parsed.username().is_empty()
                        && parsed.password().is_none()
                        && parsed.fragment().is_none()
                        && url.len() <= 2048,
                    "expected HTTPS destination"
                );
                sqlx::query("INSERT INTO bot_destinations VALUES($1,$2) ON CONFLICT DO NOTHING")
                    .bind(id)
                    .bind(url)
                    .execute(&mut *tx)
                    .await?;
                event.push_str(&format!(" {}", parsed.host_str().unwrap_or_default()));
            }
            ("clear-webhooks", []) => {
                sqlx::query("DELETE FROM bot_destinations WHERE bot=$1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("UPDATE bots SET webhook='',hook_secret='' WHERE id=$1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            _ => anyhow::bail!("unknown application policy command"),
        }
        sqlx::query("INSERT INTO bot_audit(actor,bot,target,action) VALUES($1,$2,$3,$4)")
            .bind(owner)
            .bind(id)
            .bind(target)
            .bind(event)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
