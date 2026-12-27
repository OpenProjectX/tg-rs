-- Reference the immutable sender/random_id pair, never a different viewer's local pts.
ALTER TABLE messages ADD COLUMN reply_sender bigint, ADD COLUMN reply_random bigint,
 ADD COLUMN edited integer, ADD COLUMN original_body text,
 ADD FOREIGN KEY(reply_sender,reply_random) REFERENCES messages(sender,random_id);
CREATE TABLE reactions (
 sender bigint NOT NULL, random_id bigint NOT NULL, actor bigint NOT NULL REFERENCES accounts,
 emoji text NOT NULL, PRIMARY KEY(sender,random_id,actor),
 FOREIGN KEY(sender,random_id) REFERENCES messages(sender,random_id)
);
CREATE TABLE message_changes (
 owner_id bigint NOT NULL, pts integer NOT NULL, message_id integer NOT NULL,
 PRIMARY KEY(owner_id,pts), FOREIGN KEY(owner_id,message_id) REFERENCES inbox(owner_id,pts) ON DELETE CASCADE
);
CREATE TRIGGER wake_message_change AFTER INSERT ON message_changes FOR EACH ROW EXECUTE FUNCTION notify_inbox();
