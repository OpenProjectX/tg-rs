# Evaluation runbook

## Service boundary

Run at least two processes on separate hosts with the same LDAP realm or OIDC issuer, master key and database writer endpoint. Use a TLS reverse proxy on each host with the backend on loopback. The [example systemd unit](../deploy/tg-rs.service) expects the release binary in /opt/tg-rs/current and a root-owned config file with mode 0600. Migrations are an explicit, separate step. Test the unit and TLS configuration on the target distribution.

Expose POST /api and the [documented workspace routes](workspace.md) through HTTPS. Allow 8 MiB for POST /v1/files, 4 KiB for POST /v1/session/ldap and 24 KiB for other bodies. Keep /metrics private. Preserve the layer and wait headers. Disable caching, request/response body logging and automatic retries of POSTs. Strip authorization and cookies from logs. Limit request headers, concurrent connections, slow readers, and requests per client IP, especially on the enrollment endpoint. Set the upstream timeout above 12 seconds. Expose /live and /ready only to health checkers. Readiness verifies a writable database connection. It cannot certify replication, end-to-end delivery, or a functioning identity provider.

The application uses 32 database connections per replica at most, including a dedicated LISTEN connection. Avoid transaction-pooling proxies for LISTEN. Allow for migration, operator, replication and maintenance connections. The server caps active encrypted RPC processing at 128 and waiting change requests at 4,096 per replica. Each node admits eight concurrent object store transfers. Limit workspace request rates and upload bandwidth at the edge. These limits are admission settings, not measured safe throughput. It allows 16 unexpired devices per user and 60 new sends per sender per fixed minute. Duplicate retries do not consume the send quota.

## Data access

Use a dedicated database with a restricted schema search path. Apply migrations as a separate owner with DDL privileges. Create a LOGIN role tg_runtime, then apply [deploy/grants.sql](../deploy/grants.sql) as owner after migrations, including after upgrades.

Keep account enable/disable privileges with an operator. The main test harness runs the server under [these runtime grants](../deploy/grants.sql) and uses owner credentials for migrations and operator actions. The failover drill uses disposable owner credentials. Verify role grants against the deployed schema before rollout. Enable verified TLS on remote database connections. Restrict access to database backups, application memory, the server environment and the master key. Root key compromise plus device nonces can expose session keys. There is no forward secrecy for this bootstrap.

## Delivery and failover

A send locks the two active accounts in numeric order, checks the sender's persistent random ID and writes the message, both inbox entries, both cursors and device replay state within one transaction. An inbox pts doubles as a message ID. Read updates also consume pts, so individual message IDs can skip numbers. Rooms use their own sequence and read watermarks. A process sends its RPC response only after commit. On uncertain delivery, issue a fresh RPC envelope with the same logical random ID and content. The CLI demo is not a durable client outbox.

PostgreSQL notifications carry account IDs only. A missed notification delays live delivery until the next database check. Each waiting request releases its database transaction, subscribes, checks the cursor and revalidates the device before returning content. Loss of a server requires reconnect and retry through another node. Sticky routing is unnecessary. One device should serialize RPCs.

The database remains a single write primary. Hot recipients serialize concurrent sends. Each replica sees every notification. Test the intended workload before scaling replicas, including database lock wait time, WAL, notification delivery, response sizes and reconnect bursts. Stop scaling the application when the database becomes the bottleneck.

1. For a production HA evaluation, configure synchronous replication across failure domains and a single writer endpoint. Have an external HA manager enforce fencing, safe promotion and synchronous replica membership. The server cannot enforce these policies. Monitor replication state separately from readiness.
2. Before promotion, isolate the old primary and confirm the candidate has all acknowledged WAL. If that cannot be established, keep writes stopped and assess potential loss.
3. Promote and route to the new writer. Restore synchronous redundancy before resuming the required durability policy. Verify a previously acknowledged message, duplicate retry, fresh send and offline recovery. Monitor failed requests and device reauthorization.
4. Rebuild the former primary as a standby. Rehearse backup restoration separately. After restoring older replay state, revoke all device records, rotate the session master key and require fresh enrollment before opening traffic.

The legacy tests/failover.sh drill deliberately kills the disposable primary and manually promotes a synchronous standby. It starts a new process against that standby and tests a retry and fresh writes while redundancy is degraded. It does not test election, automatic client routing, network partitions or regional disaster recovery.

## Kubernetes evaluation

Build with `docker build -t tg-rs:evaluation .`. Use an internal registry and replace the placeholder image in [app-ha.yaml](../deploy/app-ha.yaml) with a pinned digest. Install CloudNativePG 1.28 and a storage provisioner across three schedulable zones. [postgres-ha.yaml](../deploy/postgres-ha.yaml) requests three instances and a required synchronous standby with [failover quorum](https://cloudnative-pg.io/docs/current/failover/). Loss of quorum can stop writes. Monitor it independently.

Run migrations for database tg with the owner before starting the Deployment. Provision tg-runtime as a Kubernetes Secret using the README variables and a tg_runtime connection to tg-db-rw with sslmode=verify-full and sslrootcert=/etc/tg-db/ca.crt. Verify the certificate matches the service hostname. The deployment mounts tg-db-ca. Mount the optional RSA secret separately if used. Restrict access to the ClusterIP with network policies and install a TLS ingress. Provide a redundant IdP and private object storage separately. These manifests have not been rolled out in a live cluster.

Scrape /metrics for request counts, 5xx responses, total elapsed microseconds, in-flight requests, database pool size and idle connections, and long-poll waiters. Watch sustained errors, pool exhaustion and latency at the ingress. Run tests/recovery.py to exercise automatic local promotion and stable routing after confirmed primary exit. The Docker harness cannot model a partition. Configure WAL archiving and tested, access-controlled backups of the database and files before storing employee data.

## Release gates

- Review the custom enrollment, key handling, binary decoding, authorization, dependency supply chain and device lifecycle with security engineers. Fuzz the exposed parser and run an independent interoperability suite.
- Test the actual IdP including employee suspension and scope mapping. Provider-only deactivation has a session expiry window. Integrate disable events for immediate offboarding.
- Add durable client retries, session renewal and the required client UX. Agree on message retention, audit retention, encryption, deletion and export rules. Current messages and audit rows persist indefinitely.
- Instrument request latency, saturation, active sessions, replication health, connection errors, update lag and queue pressure. The built-in counters do not provide latency percentiles or database replication signals. Exercise prolonged load and recovery with realistic clients.
- Verify the proxy and service unit, least-privilege roles, secrets rotation, backup restore, application rolling upgrades and automated failover in staging. Define measured availability and recovery objectives before general access.
