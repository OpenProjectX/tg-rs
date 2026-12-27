# Private workspace

## Android

The Android changes live in the sibling Telegram-Android checkout under TMessagesProj/src/main. Choose **Start Messaging** or **Add Account**. On the phone number screen, tap **Use a custom server** for tg-rs. Enter a phone number only for Telegram. Enter only an organization-approved HTTPS origin such as `https://chat.example.org`. Verify the selected HTTPS origin before entering a work password. LDAP sign-in sends credentials directly to that server, which binds to the configured directory. On OIDC deployments verify the issuer and device code before browser approval. Official account credentials, DC keys and the Telegram message database stay separate.

The native integration uses Telegram's original main tabs, dialogs, composer and account menus. Login allocates a free account slot. A separate connection sends an allowlist of boxed TL methods to `POST /v1/rpc` with the enrolled device bearer. Each response is a TL object or rpc_error. This is a fork-specific HTTPS transport. It does not implement Telegram's general TCP transport. The server accepts the Android constructor for updates.getDifference, folder zero for messages.getDialogs and InputPeerSelf for Saved Messages. Self messages use a single journal event and never increment unread totals.

The app keeps the short-lived token in memory. The native client can cache messages locally. Sign in again after a process restart or expiry. The scope is foreground direct text, directory lookup and Saved Messages. Unsupported actions in the stock UI can return errors. Group chats, channels and file transfers are currently available through the companion JSON API only. Calls, push and complete layer compatibility are unavailable.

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
| GET /v1/files/{id} | Binary download for the uploader, direct recipient or member of a room containing the file. |
| POST /v1/logout | Revoke this device across replicas. |

Set TG_BUCKET to enable files. Supply TG_S3_ENDPOINT (HTTPS), TG_S3_REGION (default us-east-1), TG_S3_KEY and TG_S3_SECRET. Precreate a private bucket and scope credentials to it. Configure object encryption, backups, monitoring and quotas. Upload and message submission are separate operations. Reconcile orphan objects and unattached uploads before enforcing retention. Treat downloads as untrusted. Malware scanning is outside this build.

Direct text and read updates use the account journal. The companion API handles file metadata and room history. Room IDs and read markers are independent of the account pts. Clients should reconcile dialogs on reconnect and page each room separately.
