-- Existing registrations are Firebase tokens, never ntfy topics.
ALTER TABLE push_devices ADD COLUMN provider text NOT NULL DEFAULT 'fcm'
    CHECK (provider IN ('fcm','ntfy'));
ALTER TABLE push_devices ADD CONSTRAINT ntfy_topic_format
    CHECK (provider <> 'ntfy' OR token ~ '^work-[0-9a-f]{48}$');
CREATE UNIQUE INDEX ntfy_topic ON push_devices(token) WHERE provider='ntfy';
