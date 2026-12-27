ALTER TABLE devices ADD COLUMN token_hash bytea UNIQUE;
CREATE TABLE rooms (
 id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
 owner_id bigint NOT NULL REFERENCES accounts,
 title text NOT NULL CHECK (length(title) BETWEEN 1 AND 100),
 broadcast boolean NOT NULL,
 last_id integer NOT NULL DEFAULT 0
);
CREATE TABLE members (
 room bigint NOT NULL REFERENCES rooms, member bigint NOT NULL REFERENCES accounts,
 PRIMARY KEY (room,member)
);
CREATE INDEX memberships ON members(member,room);
CREATE TABLE files (
 id text PRIMARY KEY, uploader bigint NOT NULL REFERENCES accounts,
 name text NOT NULL, size integer NOT NULL CHECK (size BETWEEN 1 AND 8388608),
 created timestamptz NOT NULL DEFAULT now()
);
ALTER TABLE messages ADD COLUMN file_id text REFERENCES files;
CREATE INDEX direct_file ON messages(file_id) WHERE file_id IS NOT NULL;
CREATE TABLE posts (
 room bigint NOT NULL REFERENCES rooms, id integer NOT NULL,
 sender bigint NOT NULL REFERENCES accounts, random_id bigint NOT NULL,
 body text NOT NULL CHECK(length(body) BETWEEN 1 AND 4096), file_id text REFERENCES files,
 sent_at integer NOT NULL DEFAULT floor(extract(epoch FROM clock_timestamp())),
 PRIMARY KEY(room,id), UNIQUE(sender,random_id)
);
CREATE INDEX room_file ON posts(file_id) WHERE file_id IS NOT NULL;
-- Positive peers are accounts. Negative peers are rooms.
CREATE TABLE receipts (
 owner_id bigint NOT NULL REFERENCES accounts, peer bigint NOT NULL,
 through_id integer NOT NULL CHECK(through_id>0),
 PRIMARY KEY(owner_id,peer)
);
CREATE TABLE read_updates (
 owner_id bigint NOT NULL REFERENCES accounts, pts integer NOT NULL,
 peer bigint NOT NULL REFERENCES accounts, outgoing boolean NOT NULL,
 through_id integer NOT NULL, PRIMARY KEY(owner_id,pts)
);
CREATE TRIGGER wake_read AFTER INSERT ON read_updates FOR EACH ROW EXECUTE FUNCTION notify_inbox();
