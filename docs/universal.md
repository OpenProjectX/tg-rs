# Universal server and Android client

Build one binary with `cargo build --locked --release`. The default profile is
`enterprise` and the default role is `all`. Leave the current issuer, master key,
directory and device lifetimes unchanged during upgrades. Back up PostgreSQL,
run `tg-rs migrate` as the schema owner, apply `deploy/grants.sql`, and then
roll out the binary. Version 14 adds empty tables, an index and a nullable
diagnostic timestamp. Old binaries continue using the original tables.

## Profiles and process roles

Use one database, master key, bucket and private push namespace per deployment.
Never repurpose an enterprise database as a community service. Hybrid hosting
and cross-server conversations are unsupported.

| Environment | Behavior |
| --- | --- |
| TG_PROFILE=enterprise | Existing TG_AUTH=ldap or oidc enrollment |
| TG_PROFILE=community | Username and high-entropy access key, no external identity provider |
| TG_ROLE=all | HTTP, optional TCP, directory sync, cleanup and delivery workers |
| TG_ROLE=api | Request handling only. Deploy a worker alongside it |
| TG_ROLE=worker | Directory sync, cleanup and notification delivery, no public listener |
| TG_TCP_BIND=127.0.0.1:8888 | Optional persistent intermediate or abridged TCP for enrolled devices |

For an isolated community deployment, set TG_PROFILE=community on the operator
shell and service. As the database owner, run `tg-rs invite alice`. Deliver the
printed access key privately. Treat it as a reusable password until revoked.
Only a digest is stored. The first successful login provisions the account.
Use `tg-rs disable ID` for immediate revocation of an enrolled identity.
To revoke an unused invitation delete its row in community_keys as owner.
Keep usernames stable. The runtime has no permission to mint invites.
Expose POST /v1/session/community behind HTTPS with a 4 KiB request limit and
per-source login throttling. The checked-in host configuration intentionally
only exposes LDAP on the enterprise deployment.

## Discovery and compatibility

GET /.well-known/openprojectx returns schema_version 1, profile, authentication
method, supported protocol subsets and product capabilities. Clients use the
entered HTTPS origin and reject redirects. Older deployments can still answer
/v1/config when discovery returns 404. Do not trust discovery to grant access.
Authenticated account capabilities govern available operations, and the server
validates each membership and owner action. Standard Telegram bootstrap and
stock clients are not supported. TCP accepts encrypted frames after enrollment
and shares replay protection with HTTPS. Requests are sequential per device.

## Android

Use People → Accounts to add or switch servers. Each slot has an independent
Keystore enrollment, upload queue and push subscription. The original slot
retains its existing device file. In community mode search by exact username
and long press a result to add or remove a personal contact. Contacts are a
personal address book. Knowing an account ID still permits a direct message.

Under People choose New workspace and select colleagues. A workspace is a
private group. Its owner can long press it to create a channel with the same
members. Membership is fixed at creation. Use native Reply to start a thread.
Threads and Mentions show the most recent 50 matching group messages. Mentions
use @handle tokens. Notification diagnostics report the current device's
provider, pending status and last acknowledged ntfy signal. A signal receipt
does not prove that the user saw the message.

## Operator controls

Run with the database owner credentials on a protected host. These commands
do not need the master key. The server does not expose them over the network.

* `tg-rs sessions ACCOUNT_ID` lists opaque device identifiers, Unix expiry and provider.
* `tg-rs revoke-session ACCOUNT_ID DEVICE_IDENTIFIER` revokes one device.
* `tg-rs group-policy MEMBER_ID deny` disables group and workspace creation
  for the entire issuer of that member. Use `allow` to re-enable it.
* `tg-rs disable ACCOUNT_ID` invalidates every session on the account.

The member ID selects the organization affected by group policy. It does not
identify the human operator. Restrict shell and database access accordingly.
