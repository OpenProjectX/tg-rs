-- Keep existing devices, identity generations and all Telegram peer IDs intact.
CREATE TABLE community_keys (
 handle text PRIMARY KEY CHECK(handle ~ '^[a-z][a-z0-9_]{2,31}$'),
 digest bytea UNIQUE NOT NULL CHECK(octet_length(digest)=32)
);
CREATE TABLE personal_contacts (
 owner_id bigint REFERENCES accounts, contact bigint REFERENCES accounts,
 PRIMARY KEY(owner_id,contact), CHECK(owner_id<>contact)
);
-- A workspace is a private team room. Child channels inherit its member list at creation.
CREATE TABLE team_spaces (
 room bigint PRIMARY KEY REFERENCES rooms, parent bigint REFERENCES team_spaces(room),
 CHECK(parent IS DISTINCT FROM room)
);
CREATE INDEX team_channels ON team_spaces(parent);
CREATE INDEX thread_replies ON posts(room,reply_post,id) WHERE reply_post IS NOT NULL;
ALTER TABLE push_devices ADD COLUMN last_wake timestamptz;
