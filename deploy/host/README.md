# Single-host deployment

The pilot runs at https://tg.openprojectx.org on Ubuntu 26.04. Nginx accepts TLS on 443. Certbot standalone uses port 80 for renewals. Keep 80 free for both certificate timers and restrict SSH using the host's access policy. The Rust server, PostgreSQL and Keycloak listen on loopback. The staff realm and its browser resources are accessible through nginx. The master realm, administrative API and metrics stay private. File storage is disabled on this host. This deployment has a single failure domain.

## Operations

Run on the host as root. Account creation prompts twice for a temporary password and sets a mandatory password change at first login. Transfer the temporary password privately. Registration and password grants are disabled for both application clients. No employee accounts are seeded.

```bash
tg-staff list
tg-staff add USERNAME EMAIL FIRST_NAME LAST_NAME
systemctl is-active tg-rs tg-keycloak nginx postgresql
curl -fsS http://127.0.0.1:18082/ready
curl -fsS http://127.0.0.1:18084/identity/health/ready
readlink -f /opt/tg-rs/current
```

The initial CLI uses the temporary master administrator via the local Keycloak API. Before broader rollout replace that credential with scoped administrative access and adapt the CLI. Keep /etc/tg-keycloak/runtime.env and /etc/tg-rs/server.env root-only. Disable the Keycloak account when offboarding and invoke the tg-rs disable command with migration-owner access to revoke devices immediately. Keycloak user UUIDs are stored in accounts.subject. The server operator command takes the numeric accounts.id.

```bash
runuser -u tg_owner -- env 'DATABASE_URL=postgresql:///tg?host=/var/run/postgresql&user=tg_owner' /opt/tg-rs/current/tg-rs disable ID
```

## Deployment contract

GitHub-hosted runners execute the pinned OpenProjectX/jenkins-pipelines composite action with Jenkinsfile and .jenkins/workflows/ci.yaml. The Docker build runs Rust tests and exports its binary. The TCK job uses that artifact with PostgreSQL, TDLib, Grammers, Keycloak and MinIO. Only a successful current master build reaches the deployment job. TG_RS_DEPLOY_KEY is a dedicated Ed25519 key restricted by a forced SSH command. Pin the host key in deploy/known_hosts from a trusted connection. The installer verifies the digest, swaps the active symlink, checks readiness and reverts on failure. It cannot apply schema or infrastructure changes. Review new migrations separately, back up both databases, migrate as tg_owner and reapply deploy/grants.sql before deploying a dependent binary.

The bootstrap script is for a fresh host only. Install PostgreSQL, nginx, curl, Certbot, OpenJDK 21 headless and OpenSSL, obtain a certificate for the hostname, disable the default nginx site and unpack the verified Keycloak 26.8.4 distribution into /opt. Stage the contents of deploy/host, deploy/grants.sql, deploy/tg-rs.service, deploy/tg-rs-ci-install, the trusted release binary named tg-rs and the dedicated deployment public key named tg-rs-ci.pub in /root/tg-rs-bootstrap. Run bootstrap with the expected binary SHA-256 as its only argument. It creates fresh secrets, databases and roles and imports the realm. A subsequent restart skips existing realms. Edit existing realm settings through the administrative API.

See [Keycloak reverse proxy guidance](https://www.keycloak.org/server/reverseproxy) and the [operations runbook](../../docs/operations.md).
