//! Each login binds as the employee, then reads only that entry. No service password.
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
        Ok(Self {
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
                vec!["entryUUID", "cn"],
            )
            .await
            .map_err(|_| Error::Busy)?
            .success()
            .map_err(|_| Error::Denied)?;
        let _ = ldap.unbind().await;
        let [row] = rows.try_into().map_err(|_: Vec<_>| Error::Denied)?;
        let attrs = SearchEntry::construct(row).attrs;
        let [uuid] = attrs.get("entryUUID").ok_or(Error::Denied)?.as_slice() else {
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
            now() + 900,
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
