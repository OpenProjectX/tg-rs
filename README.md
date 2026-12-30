# tg-rs

See the [0.4.0 Bot API subset, application policies and upgrade guide](docs/0.4.md).

See the [0.3.0 upgrade and delivery guide](docs/0.3.md) and [universal profiles, server roles and Android discovery](docs/universal.md). The existing enterprise installation remains the default.

Rust server for an internal messaging pilot. The [Android fork](https://github.com/OpenProjectX/Telegram-Android) is shared by both profiles. For enterprise, enter a work server on launch and authenticate with LDAP or OIDC. Telegram's Android chat UI uses [encrypted MTProto 2.0 over HTTPS](docs/workspace.md) with a small enterprise RPC extension. Stock Telegram clients cannot enroll.

**Status — for isolated evaluation.** This is a single-organization MVP with an independently tested wire path. It has no external security review or production load qualification. The server can read messages and PostgreSQL stores the text. There is no end-to-end encryption.

The [OpenProjectX pilot](https://tg.openprojectx.org/v1/config) uses [direct ldap-rs authentication](docs/0.3.md) and [private Cloudflare R2 attachments](deploy/r2/README.md). The [Android fork](https://github.com/OpenProjectX/Telegram-Android/blob/master/OPENPROJECTX.md) builds a separately signed ARM64 package.

## Run the demo

Use Linux, current stable Rust (tested with 1.97), Docker, Python 3.12 with venv, OpenSSL development headers, pkg-config and curl. Run from the repository root.

```bash
cargo build --locked
python3 -m venv .venv
source .venv/bin/activate
python3 -m pip install -r client/requirements.txt
./deploy/demo.sh
```

The demo runs an ephemeral PostgreSQL 17 container and a loopback server on port 8080. Bob sends a welcome message and you enter Alice's terminal. Try these commands.

```text
sync
find Bob
send 2 hello
history 2
quit
```

The demo removes its database on exit. For two simultaneous terminals use a dedicated development PostgreSQL database. Export the same three variables in each trusted development shell.

```bash
export DATABASE_URL='postgres://USER:PASSWORD@localhost/tg_dev'
export TG_MASTER_KEY="$(openssl rand -hex 32)"
export TG_LOCAL_ONLY=1
target/debug/tg-rs migrate
target/debug/tg-rs serve
```

In separate shells with those same values and the virtual environment activated, run `python3 client/chat.py --local Alice` and `python3 client/chat.py --local Bob`. Use `find` to discover IDs. Run `watch` in one terminal, send from the other, then press Ctrl+C to leave watch mode. Use `quit` to revoke the device. The CLI keeps its cursor in memory and starts from zero after restart.

Local issuance requires database credentials and the master key. Keep it on a development machine. Never distribute those secrets to employees. Local mode binds only to loopback, disables HTTP enrollment and uses a separate issuer namespace.

## Enterprise identity

### Direct LDAP sign-in

The deployed pilot uses [ldap-rs over LDAPS](docs/0.3.md). Set TG_AUTH=ldap, TG_LDAP_REALM to a stable directory identifier, TG_LDAP_BASE_DN to the people container and TG_LDAP_URL to an encoded local Unix socket or a verified ldaps:// endpoint. Use HTTPS at the application ingress. Keep TG_LOCAL_ONLY unset. All replicas must share the directory and the same realm value.

On the **Work server** screen, enter `https://tg.openprojectx.org` and sign in with the username and password issued by the administrator. The CLI prompts for the password interactively.

```bash
python3 client/chat.py --url https://tg.openprojectx.org --ldap USERNAME
```

The server accepts POST /v1/session/ldap with JSON username and password, binds directly as uid=USERNAME under the configured base, and reads the entryUUID and cn from that entry. It requires inetOrgPerson. Usernames are 1–64 ASCII characters, begin with an alphanumeric character and can contain letters, digits, dot, underscore, hyphen and @. Passwords must be nonempty and at most 1024 bytes. Accounts are keyed by realm and entryUUID. Credentials are used only for the bind. Temporary devices last 15 minutes. With LDAP roster sync enabled, clients sending X-TG-Device=persistent get a 90-day device by default. Set TG_DEVICE_DAYS to a value from 1 to 365 to change the lifetime of newly issued remembered devices. The [host guide](deploy/host/README.md) explains provisioning and immediate revocation.

### Optional OIDC mode

Set TG_AUTH=oidc or leave TG_AUTH unset to use the original OIDC mode. Only the selected sign-in endpoint can issue devices.

Configure one trusted OIDC provider with the OAuth [device authorization grant](https://www.rfc-editor.org/rfc/rfc8628) and [token introspection](https://www.rfc-editor.org/rfc/rfc7662). Accounts are provisioned on first login. Directory import is deferred.

1. Register a public device client and a separate confidential introspection client. Grant only intended employees the `tg.chat` scope and configure the IM audience.
2. Set the server variables below through your secret manager, leave `TG_LOCAL_ONLY` unset and terminate HTTPS at a trusted reverse proxy. The backend listener is plaintext. Restrict access to it.
3. Run `target/release/tg-rs migrate` once with migration credentials, then start each replica with `target/release/tg-rs serve` and runtime credentials.
4. On employee devices set only `TG_ISSUER` and `TG_PUBLIC_CLIENT_ID`. Run `python3 client/chat.py --url https://chat.corp.example` and follow the browser instructions.

| Server variable | Value |
|---|---|
| DATABASE_URL | PostgreSQL writer endpoint with verification, e.g. `postgres://service@db.example/tg?sslmode=verify-full` |
| TG_MASTER_KEY | Same random 32 bytes encoded as 64 hex digits on every node, stored separately from PostgreSQL |
| TG_BIND | Optional backend address, defaults to `127.0.0.1:8080` |
| TG_ISSUER | Exact HTTPS issuer, e.g. `https://id.example/realms/staff` |
| TG_INTROSPECTION_URL | Provider's HTTPS access-token introspection endpoint |
| TG_CLIENT_ID, TG_CLIENT_SECRET | Confidential client credentials for HTTP Basic |
| TG_PUBLIC_CLIENT_ID | Public device client ID advertised to Android by /v1/config |
| TG_AUDIENCE | Required API audience in a string or array |

The CLI discovers the provider, requests `openid tg.chat`, and submits the **access token** to `POST /v1/session` over HTTPS. The server relies on authenticated introspection with active, issuer, subject, expiration, audience and scope checks. This is delegated OAuth authorization from an OIDC provider. The server does not consume ID tokens. Accounts are keyed by issuer and subject. First sign-in adds the account to directory search. All enabled accounts within one issuer can discover and message one another. Display names can collide.

An OIDC device lasts at most 15 minutes and never beyond token expiry. Sign in again to renew. Changes at the provider alone may take that long to take effect. For immediate server-side offboarding run `tg-rs disable USER_ID` with operator database credentials. This invalidates existing device generations. `tg-rs enable USER_ID` requires fresh sign-in. Neither operation retracts content already delivered. Login, logout and operator state changes write audit rows.

## Wire contract

The server supports a subset of layers 229, 233 and 237. OIDC enrollment accepts `Authorization: Bearer …`. Both enrollment methods support `X-TG-Layer: 233` or the Android fork’s `X-TG-Layer: 237` (default 229). Treat the entire JSON response as sensitive. It carries an opaque workspace api_token, an auth key in hex, signed 64-bit salt and session ID, account ID, layer and Unix expiry. Use lossless integer decoding. Session keys are derived from a random per-device nonce and an external root key. Root rotation breaks existing MTProto keys. Revoke device records as part of rotation to invalidate workspace tokens as well.

Send a single [MTProto 2.0 encrypted message](https://core.telegram.org/mtproto/description) containing a boxed TL method to `POST /api` as `application/octet-stream`. Keep one in-flight RPC per device. Use strictly increasing client message IDs and odd content sequence numbers. Retry uncertain sends with a new envelope and the **same** random ID, recipient and body. The server rejects repeated envelopes and conflicting ID reuse. The CLI prints the random ID for diagnostics. Production clients must persist pending sends before transmitting.

| RPC | Implemented subset |
|---|---|
| invokeWithLayer, initConnection | Enrolled layer and basic initialization without optional flags |
| help.getConfig, help.getNearestDc, users.getUsers | Minimal single-DC configuration and self lookup |
| contacts.getContacts | Enabled directory, capped at 1,000 |
| messages.getDialogs, messages.readHistory | Direct and group dialogs, read markers and unread counts |
| contacts.search | Case-insensitive name, work email, department or handle substring within issuer, up to 100 accounts |
| messages.sendMessage | Text and simple replies to InputPeerSelf, InputPeerChat and InputPeerUser with access hash zero, 1–4096 Unicode scalar values, no rich content |
| messages.getHistory | Reverse chronological, up to 100 rows, exclusive offset_id, nonnegative date and ID filters, zero hash and add_offset |
| updates.getState | Per-account pts, date, unread count, zero qts and seq |
| updates.getDifference | Direct and group messages, edits, reactions and read updates, up to 100 per page, optional pts_limit, qts zero |
| messages.editMessage, messages.sendReaction | Author edits and one emoji per member |
| messages.search | Per-conversation text search with empty filter |
| work.request | [Directory, groups, files and cross-chat search](docs/workspace.md) |
| auth.logOut | Revokes this device |

For live changes set `X-TG-Wait: 1` on getDifference. The server waits up to seven seconds without holding a database connection, then rechecks authorization and history. Use the returned intermediate state for the next page. Persist the cursor only after applying messages. Do not skip missing incoming messages by jumping straight to a send receipt's pts.

Unsupported methods return encrypted RPC errors. Invalid credentials or envelopes return HTTP 401. MTProto requests are limited to 24 KiB.

For optional post-enrollment [key negotiation](https://core.telegram.org/mtproto/auth_key), mount the same dedicated 2048-bit RSA private PEM on each node and set `TG_RSA_PEM` to its path. Distribute the matching public key independently. Supply the device api_token as a bearer on all three plain /api envelopes. Only req_pq_multi, req_DH_params with permanent p_q_inner_data_dc for DC 1 and set_client_DH_params are supported. Finish within 60 seconds. Successful negotiation replaces the bootstrap key and salt, retaining the enrolled session ID. The Android workspace and CLI do not require this option. Phone login, arbitrary TCP clients, containers, push, calls and full Telegram layer coverage remain out of scope.

## Operations and evidence

See the [deployment and recovery runbook](docs/operations.md), [workspace and Android guide](docs/workspace.md) and [compatibility tests](tests/README.md). The [earlier architecture proposal](docs/architecture-proposal.md) and [capacity worksheet](capacity.py) describe hypothetical future loads.

The [vendored Grammers source](vendor/) comes from [Grammers](https://codeberg.org/Lonami/grammers) commit b2840bdc1db78047a874ea9dab8996b566097bc4. It includes the layer 229 TL generator, parser, types, grammers-crypto interoperability crate and AES-IGE module under [MIT](vendor/LICENSE-MIT) or [Apache 2.0](vendor/LICENSE-APACHE). The server implementation is independent of Telegram and Teamgram.
