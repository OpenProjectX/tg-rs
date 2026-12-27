-- One pending wake-up per device. Message contents never leave the IM server.
CREATE TABLE push_devices (
    device bigint PRIMARY KEY REFERENCES devices(key_id) ON DELETE CASCADE,
    token text NOT NULL CHECK (octet_length(token) BETWEEN 32 AND 4096),
    pending integer, due timestamptz, attempts integer NOT NULL DEFAULT 0
);
CREATE INDEX push_due ON push_devices(due) WHERE due IS NOT NULL;
CREATE FUNCTION queue_work_push() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE author bigint;
BEGIN
    IF TG_TABLE_NAME='inbox' THEN
        author := NEW.sender;
    ELSE
        SELECT sender INTO author FROM posts WHERE room=NEW.room AND id=NEW.post_id;
    END IF;
    IF author <> NEW.owner_id THEN
        UPDATE push_devices p SET pending=NEW.pts, due=least(p.due,now()+interval '2 seconds'), attempts=0
        FROM devices d WHERE d.key_id=p.device AND d.owner_id=NEW.owner_id
            AND d.expires_at>now();
    END IF;
    RETURN NULL;
END;
$$;
CREATE TRIGGER push_direct AFTER INSERT ON inbox FOR EACH ROW EXECUTE FUNCTION queue_work_push();
CREATE TRIGGER push_group AFTER INSERT ON group_delivery FOR EACH ROW EXECUTE FUNCTION queue_work_push();
