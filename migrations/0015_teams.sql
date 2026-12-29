ALTER TABLE members ADD COLUMN manager boolean NOT NULL DEFAULT false;
ALTER TABLE team_spaces ADD COLUMN listed boolean NOT NULL DEFAULT false;
CREATE TABLE thread_state (
 room bigint NOT NULL, member bigint NOT NULL, root integer NOT NULL,
 following boolean, seen integer NOT NULL DEFAULT 0,
 PRIMARY KEY(room,member,root),
 FOREIGN KEY(room,member) REFERENCES members ON DELETE CASCADE,
 FOREIGN KEY(room,root) REFERENCES posts
);
CREATE TABLE registration (
 identity text PRIMARY KEY, ticket text NOT NULL UNIQUE, proof bytea NOT NULL,
 created timestamptz NOT NULL DEFAULT now(), attempts int NOT NULL DEFAULT 0,
 delivered boolean NOT NULL DEFAULT false
);
CREATE INDEX registration_age ON registration(created);

-- Retain immutable delivery IDs for retry, read markers and per-device recovery.
CREATE TABLE deletions (
 owner_id bigint NOT NULL REFERENCES accounts, pts integer NOT NULL,
 message_id integer NOT NULL, PRIMARY KEY(owner_id,pts), UNIQUE(owner_id,message_id)
);
CREATE TRIGGER wake_delete AFTER INSERT ON deletions FOR EACH ROW EXECUTE FUNCTION notify_inbox();
CREATE VIEW live_inbox AS SELECT i.* FROM inbox i WHERE NOT EXISTS
 (SELECT FROM deletions d WHERE d.owner_id=i.owner_id AND d.message_id=i.pts);
CREATE VIEW live_delivery AS SELECT g.* FROM group_delivery g WHERE NOT EXISTS
 (SELECT FROM deletions d WHERE d.owner_id=g.owner_id AND d.message_id=g.pts);
CREATE VIEW visible_posts AS SELECT m.member viewer,p.* FROM members m JOIN rooms r ON r.id=m.room
 JOIN posts p ON p.room=m.room WHERE r.broadcast OR EXISTS
 (SELECT FROM live_delivery d WHERE d.owner_id=m.member AND d.room=p.room AND d.post_id=p.id);
CREATE OR REPLACE VIEW timeline AS
SELECT i.owner_id,i.pts,i.peer,m.sender,m.recipient,m.sent_at,m.body,a.display_name,
 (SELECT pts FROM live_inbox WHERE owner_id=i.owner_id AND sender=m.reply_sender AND random_id=m.reply_random) reply,
 m.edited,
 (SELECT emoji FROM reactions WHERE sender=m.sender AND random_id=m.random_id AND actor=i.owner_id) mine,
 ARRAY(SELECT emoji FROM reactions WHERE sender=m.sender AND random_id=m.random_id AND actor=i.peer AND actor<>i.owner_id) theirs,
 NULL::text title,0 AS participants
 FROM live_inbox i JOIN messages m USING(sender,random_id) JOIN accounts a ON i.peer=a.id
UNION ALL
SELECT g.owner_id,g.pts,-g.room,p.sender,-g.room,p.sent_at,p.body,a.display_name,
 (SELECT pts FROM live_delivery WHERE room=g.room AND owner_id=g.owner_id AND post_id=p.reply_post),p.edited,
 (SELECT emoji FROM group_reactions WHERE room=g.room AND post_id=g.post_id AND actor=g.owner_id),
 ARRAY(SELECT emoji FROM group_reactions WHERE room=g.room AND post_id=g.post_id AND actor<>g.owner_id),r.title,(SELECT count(*)::int FROM members WHERE room=g.room)
 FROM live_delivery g JOIN posts p ON p.room=g.room AND p.id=g.post_id
 JOIN members b ON g.room=b.room AND g.owner_id=b.member
 JOIN accounts a ON a.id=p.sender JOIN rooms r ON r.id=g.room;
