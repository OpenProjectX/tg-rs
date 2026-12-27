CREATE TABLE group_delivery (
 owner_id bigint NOT NULL REFERENCES accounts, pts integer NOT NULL,
 room bigint NOT NULL, post_id integer NOT NULL,
 PRIMARY KEY(owner_id,pts), UNIQUE(owner_id,room,post_id),
 FOREIGN KEY(room,post_id) REFERENCES posts(room,id)
);
CREATE INDEX group_history ON group_delivery(owner_id,room,pts);
-- Map existing group posts to each viewer's global message IDs once.
INSERT INTO group_delivery
SELECT m.member, a.pts+row_number() OVER(PARTITION BY m.member ORDER BY p.sent_at,p.room,p.id),p.room,p.id
FROM members m JOIN posts p USING(room) JOIN rooms r ON p.room=r.id
JOIN accounts a ON m.member=a.id WHERE NOT r.broadcast;
UPDATE accounts a SET pts=g.latest FROM
 (SELECT owner_id,max(pts) latest FROM group_delivery GROUP BY owner_id) g WHERE g.owner_id=a.id;
CREATE TRIGGER wake_group AFTER INSERT ON group_delivery FOR EACH ROW EXECUTE FUNCTION notify_inbox();
CREATE TABLE group_reads (
 owner_id bigint NOT NULL, pts integer NOT NULL, room bigint NOT NULL REFERENCES rooms,
 through_id integer NOT NULL, PRIMARY KEY(owner_id,pts),
 FOREIGN KEY(owner_id,through_id) REFERENCES group_delivery(owner_id,pts)
);
CREATE TRIGGER wake_group_read AFTER INSERT ON group_reads FOR EACH ROW EXECUTE FUNCTION notify_inbox();

ALTER TABLE posts ADD COLUMN reply_post integer, ADD COLUMN original_body text, ADD COLUMN edited integer,
 ADD FOREIGN KEY(room,reply_post) REFERENCES posts(room,id);
CREATE TABLE group_reactions (
 room bigint NOT NULL,post_id integer NOT NULL,actor bigint NOT NULL REFERENCES accounts,
 emoji text NOT NULL,PRIMARY KEY(room,post_id,actor),FOREIGN KEY(room,post_id) REFERENCES posts(room,id)
);
CREATE TABLE group_changes (
 owner_id bigint NOT NULL,pts integer NOT NULL,message_id integer NOT NULL,
 PRIMARY KEY(owner_id,pts), FOREIGN KEY(owner_id,message_id) REFERENCES group_delivery(owner_id,pts)
);
CREATE TRIGGER wake_group_change AFTER INSERT ON group_changes FOR EACH ROW EXECUTE FUNCTION notify_inbox();
CREATE VIEW timeline AS
SELECT i.owner_id,i.pts,i.peer,m.sender,m.recipient,m.sent_at,m.body,a.display_name,
 (SELECT pts FROM inbox WHERE owner_id=i.owner_id AND sender=m.reply_sender AND random_id=m.reply_random) reply,
 m.edited,
 (SELECT emoji FROM reactions WHERE sender=m.sender AND random_id=m.random_id AND actor=i.owner_id) mine,
 ARRAY(SELECT emoji FROM reactions WHERE sender=m.sender AND random_id=m.random_id AND actor=i.peer AND actor<>i.owner_id) theirs,
 NULL::text title,0 AS participants
 FROM inbox i JOIN messages m USING(sender,random_id) JOIN accounts a ON i.peer=a.id
UNION ALL
SELECT g.owner_id,g.pts,-g.room,p.sender,-g.room,p.sent_at,p.body,a.display_name,
 (SELECT pts FROM group_delivery WHERE room=g.room AND owner_id=g.owner_id AND post_id=p.reply_post),p.edited,
 (SELECT emoji FROM group_reactions WHERE room=g.room AND post_id=g.post_id AND actor=g.owner_id),
 ARRAY(SELECT emoji FROM group_reactions WHERE room=g.room AND post_id=g.post_id AND actor<>g.owner_id),r.title,(SELECT count(*)::int FROM members WHERE room=g.room)
 FROM group_delivery g JOIN posts p ON p.room=g.room AND p.id=g.post_id
 JOIN members b ON g.room=b.room AND g.owner_id=b.member
 JOIN accounts a ON a.id=p.sender JOIN rooms r ON r.id=g.room;
