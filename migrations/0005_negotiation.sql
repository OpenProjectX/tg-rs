ALTER TABLE devices ADD COLUMN wrapped_key bytea;
ALTER TABLE devices ADD COLUMN handshake bytea;
ALTER TABLE devices ADD COLUMN handshake_deadline timestamptz;
ALTER TABLE devices ADD COLUMN handshake_mid bigint NOT NULL DEFAULT 0;
