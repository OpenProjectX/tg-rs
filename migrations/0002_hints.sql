CREATE FUNCTION notify_inbox() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('tg_inbox', NEW.owner_id::text);
    RETURN NULL;
END;
$$;
CREATE TRIGGER wake_device AFTER INSERT ON inbox
FOR EACH ROW EXECUTE FUNCTION notify_inbox();
