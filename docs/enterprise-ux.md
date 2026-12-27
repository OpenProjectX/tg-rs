# Enterprise messaging on Android

Product direction for the enterprise-only Android fork. See [the workspace guide](workspace.md) for current functionality. The first deployment serves one organization. Guests, federation and public discovery are out of scope.

## The first five minutes

A new hire signs in and sees Chats. Existing conversations and team announcements appear immediately. If there are none, the native empty state says **Find a colleague** with a **Start a chat** action. No sample conversation, permission request or invitation prompt appears. The compose button opens the same picker.

The new hire types “Chen” into search and sees two people. Each row has an avatar, name and a second line with department and work handle. Tapping the right person opens the conversation immediately. The avatar opens their work profile. Sending a message creates a single shared conversation across devices. An eligible colleague who has never signed in receives the message on first login.

## Navigation

| Surface | Work behavior |
| --- | --- |
| Chats | Default landing page. DMs, groups and team channels share one chronological list. Keep Telegram's pins, unread indicators, swipe actions and folders where supported. |
| People | Use the Contacts tab position, icon, native rows and search. Show favorites, recent collaborators and the directory. A department filter helps distinguish colleagues. Favorites are private shortcuts. |
| Search | Group results under Chats, People and Messages as each becomes available. Deduplicate current conversations and person matches. Keep queries within the selected organization. |
| Compose | Start with a person picker. Expose New group and New channel only after the complete flows work and the user has permission. |
| Profile and Settings | Show organization name, server and work identity. Directory-managed fields are read-only. Keep device sessions, notifications, appearance and sign out. |
| Calls | Hide until supported. |

Use Telegram's tab, cell, search, profile, chat, theme and animation components. Keep the existing settings structure for organization information. Avoid a separate work dashboard. Use account-scoped string choices, menus and capability checks. Use the enterprise entry point for all sign-ins.

## People and privacy

- Any two enabled human members of the same organization can start a DM across departments and teams. No phone number, address-book entry, invitation, mutual approval or shared group is required.
- Keep the device address book separate. Skip sync, OS contact writes, phone lookup, contact permission prompts and badges for work accounts. Remove Add Contact, Invite Friends, contact sharing suggestions and public discovery from all work entry points, including long presses and profile menus.
- Search approved fields only. Start with display name and work handle. Add work email and department when the organization supplies them. Rank exact handles above prefixes and substrings. Show a unique handle for duplicate names. Never expose personal phone numbers. Support non-Latin names.
- Users can mute or report a conversation. Apply server-side abuse limits. An ability to start a DM grants no access to another user's history or private rooms.
- Across work sessions, isolate results, recent searches, autocomplete, notifications, attachments and drafts by account. Cancel outstanding requests and ignore late responses. Never forward work data to a personal account by default.

## Directory and identity

Before the directory changes, LDAP login in src/directory.rs reads entryUUID and cn. src/auth.rs provisions accounts at login. In src/rpc.rs, contacts.getContacts returns up to 1,000 other enabled accounts for the same issuer, contacts.search matches display names, and DM delivery checks enabled status and issuer. The initial list is incomplete for larger organizations and excludes unprovisioned employees.

1. Configure a read-only LDAP search restricted to eligible employees. Run a background import with paging and a periodic reconciliation. Use the same issuer and entryUUID as login. Upsert without issuing a session. Preserve the account ID across renames and login races. Keep administrator suspensions independent from directory updates.
2. Record work handle, approved profile fields and directory status. Only reconcile removals after a complete successful snapshot. Alert on stale sync or unusually large removals. Explicit suspension should revoke sessions immediately. A recycled username with a new entryUUID must create a separate identity.
3. Serve indexed search from PostgreSQL with bounded results, stable ordering and cursor pagination for browsing. Keep a small recent list for startup. Use Telegram contacts.search for the picker where possible. Expose paging and richer work profile fields through a small authenticated extension if needed. Never perform an LDAP search for every keystroke.
4. Recheck organization membership and enabled status at message commit, room access and file download. Suppress departed users from search, keep permitted history with an inactive label and disable new sends. Invalidate caches on suspension and sign-out.
5. The single-issuer pilot can use the existing boundary. Before hosting multiple organizations or mapping multiple identity providers to one organization, introduce explicit organization membership and trusted identity linking. Never link identities by matching email alone. OIDC login alone does not provide an employee roster.

## Teams and channels

A **team** is a membership boundary such as Engineering. A **channel** is a named conversation within it such as Releases. A **group** is an ad hoc conversation with an explicit member list. A **DM** is independent of those memberships.

Start with one organization announcement channel, visible to employees with posting restricted to designated publishers. Add team channels using Telegram's group conversation UI and a team filter in Chats. Standard channels inherit team membership. Private channels require explicit membership within the team. Apply membership changes to search, delivery, history and attachment access. Decide history visibility for new members before enabling team auto-enrollment. The existing JSON room API is a starting point. Android still needs transport and UI integration.

## Delivery order and acceptance

1. **People and first message.** Import eligible LDAP users, enable work directory search and compose, remove phone contact actions and provide a useful empty state. Test a new account with zero phone permissions, duplicate names, a non-Latin name, a directory larger than 1,000 people and a recipient signing in for the first time. Verify retrying a send creates one message. Verify a disabled or foreign ID fails even when supplied directly.
2. **Daily work.** Deliver reliable background notifications, unread state, reconnect, replies, attachment upload and download, message search and group chat. Test offline recovery, multi-device reads and revoked attachment access.
3. **Organization collaboration.** Add team membership, announcements, channel permissions, mentions and notification controls. Test membership removal while a client is online and while offline.
4. **Rollout gates.** Validate account isolation across work sessions, offboarding, audit access, retention policy, backup restoration, load and failover before broad deployment. Check that no phone login or phonebook permission appears with each Android release.
