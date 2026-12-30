//! Employee binds are separate from the optional read-only roster sync.
use crate::{Error, Shared, auth, now};
use axum::{Json, extract::State, http::HeaderMap};
use ldap3::{LdapConnAsync, Scope, SearchEntry};
use serde::Deserialize;
use std::{env, time::Duration};
use tokio::{sync::Semaphore, time::timeout};

pub struct Directory {
    endpoint: String,
    base: String,
    pub issuer: String,
    slots: Semaphore,
    device_lifetime: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    username: String,
    password: String,
}

impl Directory {
    pub fn load() -> anyhow::Result<Self> {
        let endpoint = env::var("TG_LDAP_URL")?;
        let url = reqwest::Url::parse(&endpoint)?;
        anyhow::ensure!(
            matches!(url.scheme(), "ldaps" | "ldapi")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && matches!(url.path(), "" | "/"),
            "TG_LDAP_URL must be an LDAPS endpoint or an encoded LDAPI socket"
        );
        let base = env::var("TG_LDAP_BASE_DN")?;
        let realm = env::var("TG_LDAP_REALM")?;
        anyhow::ensure!(
            !base.trim().is_empty() && valid_uid(&realm),
            "invalid directory configuration"
        );
        // Only offer remembered devices where removals are reconciled.
        let device_lifetime = if env::var("TG_LDAP_SYNC_SECONDS").is_ok() {
            let days: i64 = env::var("TG_DEVICE_DAYS")
                .unwrap_or_else(|_| "90".into())
                .parse()?;
            anyhow::ensure!((1..=365).contains(&days), "TG_DEVICE_DAYS outside 1..365");
            days * 86400
        } else {
            900
        };
        Ok(Self {
            device_lifetime,
            endpoint,
            base,
            issuer: format!("ldap:{realm}"),
            slots: Semaphore::new(8),
        })
    }

    async fn bind(&self, uid: &str, password: &str) -> Result<(String, String), Error> {
        // The caller validates uid before constructing the DN. Never search by supplied filter.
        let dn = format!("uid={uid},{}", self.base);
        let (conn, mut ldap) = LdapConnAsync::new(&self.endpoint)
            .await
            .map_err(|_| Error::Busy)?;
        ldap3::drive!(conn);
        let result = ldap
            .simple_bind(&dn, password)
            .await
            .map_err(|_| Error::Busy)?;
        if result.rc != 0 {
            return Err(Error::Denied);
        }
        let (rows, _) = ldap
            .search(
                &dn,
                Scope::Base,
                "(objectClass=inetOrgPerson)",
                vec!["entryUUID", "cn", "employeeType"],
            )
            .await
            .map_err(|_| Error::Busy)?
            .success()
            .map_err(|_| Error::Denied)?;
        let _ = ldap.unbind().await;
        let [row] = rows.try_into().map_err(|_: Vec<_>| Error::Denied)?;
        let attrs = SearchEntry::construct(row)
            .attrs
            .into_iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v))
            .collect::<std::collections::HashMap<_, _>>();
        if attrs
            .get("employeetype")
            .is_some_and(|v| v.iter().any(|s| s.eq_ignore_ascii_case("disabled")))
        {
            return Err(Error::Denied);
        }
        let [uuid] = attrs.get("entryuuid").ok_or(Error::Denied)?.as_slice() else {
            return Err(Error::Denied);
        };
        if uuid.is_empty() {
            return Err(Error::Denied);
        }
        let name = attrs
            .get("cn")
            .and_then(|v| v.first())
            .ok_or(Error::Denied)?;
        Ok((uuid.clone(), name.clone()))
    }
}

fn valid_uid(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b))
}

pub async fn login(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(c): Json<Credentials>,
) -> Result<Json<auth::Device>, Error> {
    let auth::Backend::Ldap(directory) = &app.idp else {
        return Err(Error::Denied);
    };
    let layer = auth::layer(&headers)?;
    if !valid_uid(&c.username)
        || c.password.is_empty()
        || c.password.len() > 1024
        || c.password.contains('\0')
    {
        return Err(Error::Denied);
    }
    let _permit = directory.slots.try_acquire().map_err(|_| Error::Busy)?;
    let (subject, name) = timeout(
        Duration::from_secs(5),
        directory.bind(&c.username, &c.password),
    )
    .await
    .map_err(|_| Error::Busy)??;
    drop(c);
    Ok(Json(
        auth::issue(
            &app.db,
            &app.secret,
            &directory.issuer,
            &subject,
            &name,
            now()
                + if headers
                    .get("x-tg-device")
                    .is_some_and(|v| v == "persistent")
                {
                    directory.device_lifetime
                } else {
                    900
                },
            layer,
        )
        .await?,
    ))
}

#[test]
fn only_simple_usernames_are_accepted() {
    assert!(valid_uid("a.test-2"));
    for uid in [
        "",
        " a",
        "a ",
        "uid=a",
        "a,b",
        "a+b",
        "a\\b",
        "*",
        "a\0",
        "a\n",
        &"a".repeat(65),
    ] {
        assert!(!valid_uid(uid));
    }
}

pub fn start_sync(app: Shared) -> anyhow::Result<()> {
    let Ok(raw) = env::var("TG_LDAP_SYNC_SECONDS") else {
        return Ok(());
    };
    let seconds: u64 = raw.parse()?;
    anyhow::ensure!(
        (5..=86400).contains(&seconds),
        "invalid directory sync interval"
    );
    let auth::Backend::Ldap(directory) = &app.idp else {
        anyhow::bail!("LDAP sync requires LDAP login")
    };
    let reader = match env::var("TG_LDAP_READER_DN") {
        Ok(dn) => {
            let pass = env::var("TG_LDAP_READER_PASSWORD")?;
            anyhow::ensure!(
                !dn.trim().is_empty() && !pass.is_empty(),
                "missing LDAP reader credentials"
            );
            Some((dn, pass))
        }
        Err(_) => {
            anyhow::ensure!(
                directory.endpoint.starts_with("ldapi://"),
                "LDAPS requires a directory reader"
            );
            None
        }
    };
    tokio::spawn(async move {
        loop {
            if !matches!(
                timeout(Duration::from_secs(60), reconcile(&app, reader.as_ref())).await,
                Ok(Ok(()))
            ) {
                tracing::warn!("directory refresh failed, retaining previous roster");
            }
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        }
    });
    Ok(())
}

async fn reconcile(app: &Shared, reader: Option<&(String, String)>) -> anyhow::Result<()> {
    use ldap3::adapters::{Adapter, EntriesOnly, PagedResults};
    let auth::Backend::Ldap(d) = &app.idp else {
        unreachable!()
    };
    let mut tx = app.db.begin().await?;
    if !sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_xact_lock(hashtextextended($1,0))")
        .bind(&d.issuer)
        .fetch_one(&mut *tx)
        .await?
    {
        return Ok(());
    }
    let (conn, mut ldap) = LdapConnAsync::new(&d.endpoint).await?;
    ldap3::drive!(conn);
    match reader {
        Some((dn, pass)) => ldap.simple_bind(dn, pass).await?,
        None => ldap.sasl_external_bind().await?,
    }
    .success()?;
    let adapters: Vec<Box<dyn Adapter<_, _>>> = vec![
        Box::new(EntriesOnly::new()),
        Box::new(PagedResults::new(400)),
    ];
    let mut rows = ldap
        .streaming_search_with(
            adapters,
            &d.base,
            Scope::OneLevel,
            "(objectClass=inetOrgPerson)",
            vec![
                "entryUUID",
                "uid",
                "cn",
                "mail",
                "ou",
                "title",
                "employeeType",
                "memberOf",
            ],
        )
        .await?;
    sqlx::query("CREATE TEMP TABLE roster(subject text PRIMARY KEY,handle text,name text,email text,dept text,title text,active boolean) ON COMMIT DROP").execute(&mut *tx).await?;
    sqlx::query("CREATE TEMP TABLE roster_groups(subject text, dn text,PRIMARY KEY(subject,dn)) ON COMMIT DROP").execute(&mut *tx).await?;
    let mut count = 0;
    while let Some(row) = rows.next().await? {
        let attrs = SearchEntry::construct(row)
            .attrs
            .into_iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v))
            .collect::<std::collections::HashMap<_, _>>();
        let get = |key: &str| {
            attrs
                .get(key)
                .and_then(|v| v.first())
                .map(String::as_str)
                .unwrap_or("")
        };
        let fields = [
            get("entryuuid"),
            get("uid"),
            get("cn"),
            get("mail"),
            get("ou"),
            get("title"),
        ];
        anyhow::ensure!(
            !fields[0].is_empty()
                && valid_uid(fields[1])
                && !fields[2].trim().is_empty()
                && fields
                    .iter()
                    .all(|s| s.len() <= 256 && !s.chars().any(char::is_control))
        );
        let active = !attrs
            .get("employeetype")
            .is_some_and(|v| v.iter().any(|s| s.eq_ignore_ascii_case("disabled")));
        sqlx::query("INSERT INTO roster VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(fields[0])
            .bind(fields[1])
            .bind(fields[2])
            .bind(fields[3])
            .bind(fields[4])
            .bind(fields[5])
            .bind(active)
            .execute(&mut *tx)
            .await?;
        for dn in attrs.get("memberof").into_iter().flatten() {
            anyhow::ensure!(!dn.is_empty() && dn.len() <= 1024);
            sqlx::query("INSERT INTO roster_groups VALUES ($1,$2) ON CONFLICT DO NOTHING")
                .bind(fields[0])
                .bind(dn)
                .execute(&mut *tx)
                .await?;
        }
        count += 1;
    }
    rows.finish().await.success()?;
    ldap.unbind().await?;
    // An ACL error can produce a successful but empty search. Fail closed on the import.
    anyhow::ensure!(count > 0, "empty directory");
    sqlx::query("INSERT INTO accounts(issuer,subject,handle,display_name,work_email,department,job_title,directory_active)
        SELECT $1,subject,handle,name,email,dept,title,active FROM roster ORDER BY subject
        ON CONFLICT(issuer,subject) DO UPDATE SET
        handle=excluded.handle,display_name=excluded.display_name,work_email=excluded.work_email,
        department=excluded.department,job_title=excluded.job_title,directory_active=excluded.directory_active,
        generation=accounts.generation+(accounts.directory_active AND NOT excluded.directory_active)::int
        WHERE (accounts.handle,accounts.display_name,accounts.work_email,accounts.department,accounts.job_title,accounts.directory_active)
        IS DISTINCT FROM (excluded.handle,excluded.display_name,excluded.work_email,excluded.department,excluded.job_title,excluded.directory_active)")
        .bind(&d.issuer).execute(&mut *tx).await?;
    sqlx::query("UPDATE accounts a SET directory_active=false,generation=generation+1
        WHERE issuer=$1 AND id<1000000000000 AND directory_active AND NOT EXISTS(SELECT 1 FROM roster r WHERE r.subject=a.subject)")
        .bind(&d.issuer).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM app_groups g USING accounts a WHERE a.id=g.account AND a.issuer=$1 AND NOT EXISTS(SELECT FROM roster_groups r WHERE r.subject=a.subject AND r.dn=g.group_dn)").bind(&d.issuer).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO app_groups SELECT a.id,r.dn FROM accounts a JOIN roster_groups r ON r.subject=a.subject WHERE a.issuer=$1 ON CONFLICT DO NOTHING").bind(&d.issuer).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
