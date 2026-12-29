# OpenProjectX single-host deployment

The pilot runs at https://tg.openprojectx.org on Ubuntu 26.04. Nginx accepts TLS on 443. Keep port 80 available for Certbot standalone renewals. The Rust server and PostgreSQL listen on loopback. OpenLDAP listens exclusively on /run/slapd/ldapi, accessible to root and the tg-directory group. The independent ldap-rs service on port 636 is unrelated. This deployment has a single failure domain.

## Manage the HTTPS site

Edit `deploy/host/nginx.conf` here and push to master. The Deploy Nginx site
workflow runs separately from Rust CI and can also be dispatched from master.
A site-only change does not rebuild or restart tg-rs. Revert the change and
push again to roll it back. For mixed changes keep routes compatible with
both binary versions during the rollout.

The shared nginx-site action sends the committed file with the dedicated
NGINX_SITE_KEY and deploy/known_hosts. The VM accepts only this TLS hostname,
loopback port 18082, tg rate zones and a restricted native syntax. Use exact
or anchored routes, limits, timeouts and buffering as in the current file.
Keep one directive per line and use whole-line comments. The server checks
nginx -t, reloads on change, tests HTTPS and restores failed changes.
NGINX_SITE_KEY cannot install the app binary. Keep TLS and admin keys on the VM.

For a new host, provision the certificate and enroll the site public key
through nginx-vm before dispatching the workflow.

## Manage staff over SSH

Run these commands as root on the deployment host. Replace the example arguments. Creating or changing a password prompts twice without echo. The password takes effect immediately and is not a one-time password. Set it privately. The helper uses slappasswd with the OpenLDAP Argon2 module and performs directory administration through local SASL EXTERNAL. There is no self-registration or browser approval.

```bash
tg-staff list
tg-staff add USERNAME EMAIL FIRST_NAME LAST_NAME
tg-staff passwd USERNAME
tg-staff lock USERNAME
```

Lock removes the LDAP password. A password reset restores sign-in unless the IM account was disabled separately. Both operations revoke existing IM sessions. Avoid editing LDAP directly for offboarding because direct LDAP edits alone leave existing IM devices valid until expiry. A locked account remains in the IM directory until disabled. For offboarding, disable the IM account as well as locking its LDAP entry. Find its numeric ID using the entryUUID from tg-staff list.

```bash
runuser -u tg_owner -- psql -d tg -c "SELECT id, subject, display_name, enabled FROM accounts WHERE issuer='ldap:tg.openprojectx.org'"
runuser -u tg_owner -- env 'DATABASE_URL=postgresql:///tg?host=/var/run/postgresql&user=tg_owner' /opt/tg-rs/current/tg-rs disable ID
```

## Verification

```bash
systemctl is-active tg-rs slapd nginx patroni etcd pgbouncer
curl -fsS http://127.0.0.1:18082/ready
curl -fsS https://tg.openprojectx.org/v1/config
readlink -f /opt/tg-rs/current
```

The public config should report LDAP and files enabled. Administrative routes and Prometheus metrics are private. Keep /etc/tg-rs/server.env and /etc/tg-rs/r2.env root-only. Back up OpenLDAP including entryUUID values, PostgreSQL, the independent master key and attachment data. Re-creating an employee using the same uid generates a new identity. Restoring old device state requires revocation before serving traffic.

## PostgreSQL ownership

The app declares its database and roles in `database.yml`. Review changes in
`OpenProjectX/pg-vm` and sync the declaration into `apps/tg.yml` there before
provisioning. Pigsty owns the database, HBA and logins. This repository owns
SQLx migrations and `deploy/grants.sql`. The runtime connects over loopback
with its existing password. Only `tg_owner` uses local peer authentication
for schema migrations. Keep the database credential out of Git and CI.

On an initialized host, run `deploy/host/migrate` as root from a trusted
checkout. Optional arguments are the absolute path to the reviewed binary
and its matching grants file. The script neither recreates the database
nor rotates credentials. It can be repeated after a successful migration.
The fresh-host bootstrap reads the root-only `/opt/pg-vm/tg.env` provided
by pg-vm. Never rerun bootstrap on an existing LDAP installation.

## Deployment contract

GitHub-hosted runners execute the pinned OpenProjectX/jenkins-pipelines composite action with Jenkinsfile and .jenkins/workflows/ci.yaml. The Docker build runs Rust tests and exports its binary. The TCK job uses that artifact with PostgreSQL, OpenLDAP, TDLib, Grammers, and disposable OIDC and S3 fixtures. Only a successful current master build reaches the deployment job. TG_RS_DEPLOY_KEY is a dedicated Ed25519 key restricted by a forced SSH command. Pin the host key in deploy/known_hosts from a trusted connection. The installer verifies the digest, swaps the active symlink, checks readiness and reverts on failure. It cannot apply schema or infrastructure changes. Review new migrations separately, back up the data, migrate as tg_owner and reapply deploy/grants.sql before deploying a dependent binary.

The bootstrap script assumes a fresh Ubuntu 26.04 host with no existing slapd installation. Provision PostgreSQL 18 with [pg-vm](https://github.com/OpenProjectX/pg-vm) first. Install nginx, curl, Certbot, Python 3 and OpenSSL, obtain the certificate for the hostname and disable the default nginx site. Stage this directory, deploy/grants.sql, deploy/tg-rs.service, deploy/tg-rs-ci-install, the trusted binary named tg-rs, the [private R2 settings](../r2/README.md) as r2.env and the deployment public key named tg-rs-ci.pub in /root/tg-rs-bootstrap. Run bootstrap with the expected binary SHA-256 as its only argument. It sets up the local directory, migrations and runtime. Apply nginx-vm and dispatch the site workflow afterwards. Keep the directory service and file configuration in sync with CI verification.

See the [operations runbook](../../docs/operations.md).

## Directory synchronization

For this pilot, install the updated slapd.conf and tg-staff, verify with slaptest and reload slapd. Run enable-roster once as root after applying migrations and grants. It provisions a restricted reader outside the employee subtree and writes the bind secret only to the root-owned environment file. Restart tg-rs. The bootstrap script runs this step for new installs.

For other directories configure TG_LDAP_SYNC_SECONDS (5–86400), TG_LDAP_READER_DN and TG_LDAP_READER_PASSWORD. Use a read-only service identity. LDAPI can alternatively use SASL EXTERNAL with an appropriate local ACL. The employee base must contain direct inetOrgPerson children with uid, cn and entryUUID. Optional mail, ou (slash-delimited path), and title appear in People. The employeeType value disabled marks a suspended employee. LDAP removal or suspension invalidates sessions on successful reconciliation. The separate administrator enabled flag always takes precedence. A failed or completely empty search preserves the previous snapshot. Lock or administratively disable the last employee before removing the final directory entry.

The organization_policy table controls group creation per issuer. Only the operator should change this table. The default permits all active employees to create groups.

## Private ntfy broker

Apply migration 13 and the current grants before rolling out the IM binary. Place the verified Linux AMD64 ntfy 2.39.0 archive from `tests/prepare-ntfy.sh`, `ntfy-config`, `install-ntfy` and `tg-ntfy.service` together in a root-only staging directory. Install python3-bcrypt and run `./install-ntfy` as root. The installer verifies the archive digest, provisions a private dynamic systemd user, creates a restricted token for work-* topics, and loads the two private configuration files through systemd. Never commit these files. Back them up with the other server secrets.

Use the nginx location from nginx.conf for /v1/push/ntfy. Keep buffering disabled with an upstream idle timeout longer than the broker heartbeat. Deploy the site through the Nginx workflow and restart tg-rs if its configuration changed. Check `systemctl is-active tg-ntfy tg-rs`, the broker health URL at http://127.0.0.1:18083/v1/health, and HTTP 401 for unauthenticated GET /v1/push/ntfy. No external broker port is required. Both broker reads and writes require authentication. The service can only connect to loopback.

For separate hosts configure TG_NTFY_URL to a shared private HTTPS ntfy origin and TG_NTFY_TOKEN to the scoped token. Set a keepalive interval below 65 seconds. There is a limit of 4096 active subscriptions per Rust process. A broker failure delays wake-ups, while the chat timeline and live polling continue. Inspect overdue push_devices.due by provider and avoid logging tokens or topics. To rotate the token, provision a replacement in the broker, update all Rust processes, verify delivery and remove the old token.
