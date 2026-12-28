# Private workspace

## Android

The Android fork starts at **Messaging server**. Enter an approved hostname such as `tg.openprojectx.org`. Check the HTTPS origin before entering credentials. LDAP credentials go to this server. Verify the issuer before approving OIDC device codes. Phone-based sign-in, personal account restoration and the official Telegram request path are disabled.

Open **People** or tap the pencil to find colleagues by name, work handle, email or department. Tap a colleague to start a conversation. Long-press for their work profile. Select **New group**, choose colleagues and give the group a name. The paperclip lists shared files and opens Android’s document picker for sending or saving files and images up to 128 MiB.

The app encrypts enrollment with Android Keystore and reserves sequence numbers before sending. Closing the process preserves enrollment. Sign in again after expiry, administrative revocation, clearing app data or loss of the device key. The LDAP password is never saved. Android can cache chats locally. Protect the device with a screen lock. Remembered LDAP devices require directory sync. Default lifetime is 90 days. Set TG_DEVICE_DAYS before issuing new devices to adjust it. OIDC remains bounded by token expiry.

Pending text sends use Telegram’s SQLite outbox with stable random IDs. Private ntfy wake-ups, Android scheduled recovery and optional Firebase trigger authenticated catch-up. Allow notifications on the device. Android force-stop requires reopening the app. Uploads keep completed part IDs and hashes for restart. Reopening a document depends on the provider granting persistent read access. Use the paperclip to save an original.

### Private push (default)

The Android APK includes an ntfy listener in its own private Android process. No separate client, broker password or public topic is needed. The app calls the authenticated `ntfy` work RPC to register an opaque topic per enrolled device. It subscribes to `GET /v1/push/ntfy` on the same HTTPS origin with the device bearer. The server constructs the upstream topic itself. Only open, keepalive, sync and revoked lines cross this stream. The broker receives an opaque topic, timing and a fixed sync signal. It receives no chat content, sender, employee name or credentials for the IM API.

The IM process remains the only MTProto writer. An internal Android broadcast triggers authenticated catch-up from PostgreSQL on open or sync. Network errors cause a reconnect with jitter and backoff. Revoking the enrollment prevents retrieval immediately and closes the stream on the next broker event. The broker does not cache messages. The durable timeline supports recovery even if a signal is lost. Background delivery depends on Android allowing the foreground service to run. Reopen the app after force-stop. Android power management and foreground-service time limits can delay delivery.

In Notifications and Sounds, **Use Firebase instead of ntfy** is off by default. Firebase requires explicit selection and a configured deployment. Old FCM registrations retain their type until the upgraded app re-registers. Unavailable push providers never cause an automatic switch to Google. Live synchronization and scheduled recovery are independent.

For a multi-replica deployment all replicas must use the same broker and credentials. [Host setup](../deploy/host/README.md) describes the single-host deployment.

### Optional Firebase

Apply migrations and deploy/grants.sql before upgrading. Set TG_FCM_PROJECT and TG_FCM_CREDENTIALS (absolute path to a protected service account JSON file). Set TG_ANDROID_APP_ID and TG_ANDROID_API_KEY to the public Firebase SDK app ID and Android API key. Never put a server credential in either variable. The signed client accepts this public configuration only from tg.openprojectx.org for the dedicated project openprojectx-messenger. Grant the service account only cloudmessaging.messages.create. Without these settings there is no cloud delivery. FCM receives a registration token and a constant sync hint. Treat registration tokens as private. The delivery queue coalesces wake-ups by device, retries with a lease and drops expired registrations on logout. Monitor push worker warnings and overdue push_devices.due. For rotation deploy a replacement credential, restart, verify delivery and revoke the old key.

### Enterprise RPC

The fork requests layer 237 at enrollment. It sends encrypted MTProto 2.0 envelopes to `POST /api`. The existing device endpoint provisions the key, salt and session over TLS. There is one ordered writer per device. Profiles, group management and cross-chat discovery use the following boxed TL extension.

```tl
work.request#70b9dc01 data:string = DataJSON;
```

The UTF-8 JSON string contains an `op` and its arguments. The result is a standard dataJSON object. The server derives identity from the enrolled device. Direct peers are positive. Group peers use the negative room ID. See [executable examples](../tests/actions.py).

| Operation | Parameters and result |
| --- | --- |
| capabilities | Includes create_groups from organization_policy, keyed by issuer. The server also enforces this policy on creation. |
| people | Optional q, department and after (last user ID). Returns 50 items and more. Department paths use slash separators. |
| departments | Distinct visible department paths |
| groups | Up to 500 joined groups with unread counts |
| create | title and members (IDs). The creator joins automatically. |
| search | q. Latest 50 matching messages in accessible conversations |
| files | peer. Latest 100 attachments. Transfer bytes with the authenticated file endpoints. |
| history, send, read | Use the companion API peer and room-local ID conventions below. |

A separate authenticated TLS wait posts little-endian constructor `0x70b9dc02` and int32 pts to `/v1/rpc`. This returns only a cursor and wakes the MTProto difference loop. The bearer transport remains available for earlier clients. The service provides no general Telegram TCP endpoint.

Build from the sibling checkout with the Android SDK, its required NDKs, initialized submodules and Java 17. Use arm64-v8a for supported phones or x86_64 for an emulator. Copy each APK before building the next ABI. These are test-only debug artifacts. Use a dedicated test profile since the fork uses Telegram's beta package ID.

```bash
cd ../Telegram-Android
export JAVA_HOME="$HOME/.jdks/temurin-17.0.17"
./gradlew :TMessagesProj_App:assembleAfatDebug -Pandroid.injected.build.abi=arm64-v8a
adb install -t TMessagesProj_App/build/intermediates/apk/afat/debug/app.apk
```

## Identity and API

For LDAP deployments post JSON username and password to /v1/session/ldap. The server uses a fresh LDAP connection and reads the employee identity after a successful bind. It does not accept provider tokens in this mode.

For optional OIDC deployments use a Keycloak public client with OAuth device authorization enabled and a dedicated confidential introspection client. Map the tg.chat client scope to the API audience and include sub and preferred_username in introspection. Restrict the client and scope to approved staff. Use HTTPS on the issuer and all discovered endpoints. For this client they must share an authority. The [disposable test realm](../tests/containers.py) demonstrates the mapping. Its direct password grants, seeded users, temporary certificates and development settings are for tests only.

All paths use HTTPS. Send JSON except where indicated. GET /v1/config is public and returns auth and files. OIDC servers also advertise issuer and client_id. In OIDC mode POST /v1/session takes the provider access token in the Authorization bearer header and an empty body. Use the resulting api_token as the bearer for subsequent calls. Keep tokens, enrollment responses and file contents out of logs. A 401 can mean an expired device or denied access. Use 64-bit signed integers for IDs.

| Method and path | Semantics |
|---|---|
| GET /v1/dialogs?after=0 | Directory and rooms, 100 per page. The latest preview (up to 160 characters), sender and sent_at (Unix seconds) are null for empty chats. Unread totals exclude your own messages. Increment the offset by the page length while more is true. Positive peers denote employees and negative peers denote rooms. |
| POST /v1/rooms | Send `{"title":"Engineering","members":[2,3],"broadcast":false}`. Creator included automatically. Membership is fixed at 2–500 people. Only the creator can post when broadcast is true. |
| GET /v1/chats/{peer} | Latest 100 messages in chronological order. Use before or after with an exclusive message ID for older or newer pages. Check more. |
| POST /v1/chats/{peer} | Send `{"body":"Hello","random_id":123}` with an optional file_id. Persist a fresh random_id for each send and reuse the exact payload on retry. |
| POST /v1/chats/{peer}/read | Send `{"through":1}` using a local message ID from the conversation. Read markers advance monotonically. |
| POST /v1/files?name=report.pdf | Send raw bytes, 1 byte through 8 MiB. Attach the returned file_id to a message with a nonempty caption. |
| POST /v1/files?name=report.pdf&compose=true | Submit a JSON object with parts (1–128 ordered raw file IDs, 128 MiB total) and optional thumbnail (raw file ID up to 128 KiB). Every source object must belong to the caller. |
| GET /v1/files/{id}?part=0 | Fetch one zero-based segment of a shared composite. Use preview=true instead for a thumbnail. Keep every referenced part and thumbnail during orphan cleanup. |
| GET /v1/files/{id} | Binary download for the uploader, direct recipient or member of a room containing the file. |
| POST /v1/logout | Revoke this device across replicas. |

Set TG_BUCKET to enable files. Supply TG_S3_ENDPOINT (HTTPS), TG_S3_REGION (default us-east-1), TG_S3_KEY and TG_S3_SECRET. Precreate a private bucket and scope credentials to it. Configure object encryption, backups, monitoring and quotas. Upload and message submission are separate operations. Reconcile orphan objects and unattached uploads before enforcing retention. Treat downloads as untrusted. Malware scanning is outside this build.

Group and direct messages share per-viewer MTProto pts. The companion API uses room-local post IDs for groups. Never use a room-local ID as an MTProto message ID. Broadcast rooms remain on the companion API.
