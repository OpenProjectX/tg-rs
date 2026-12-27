CREATE TABLE accounts (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    issuer text NOT NULL,
    subject text NOT NULL,
    display_name text NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    generation bigint NOT NULL DEFAULT 0,
    pts integer NOT NULL DEFAULT 0 CHECK (pts >= 0),
    UNIQUE (issuer, subject)
);
CREATE TABLE devices (
    key_id bigint PRIMARY KEY,
    owner_id bigint NOT NULL REFERENCES accounts,
    nonce bytea NOT NULL CHECK (octet_length(nonce) = 32),
    salt bigint NOT NULL,
    session_id bigint NOT NULL,
    api_layer integer NOT NULL,
    generation bigint NOT NULL,
    expires_at timestamptz NOT NULL,
    last_request bigint NOT NULL DEFAULT 0,
    last_response bigint NOT NULL DEFAULT 0,
    last_seq integer NOT NULL DEFAULT -1,
    response_count integer NOT NULL DEFAULT 0
);
CREATE INDEX devices_owner ON devices(owner_id);
CREATE INDEX devices_expiry ON devices(expires_at);

CREATE TABLE messages (
    sender bigint NOT NULL REFERENCES accounts,
    random_id bigint NOT NULL,
    recipient bigint NOT NULL REFERENCES accounts,
    sent_at integer NOT NULL DEFAULT floor(extract(epoch FROM clock_timestamp())),
    body text NOT NULL CHECK (length(body) BETWEEN 1 AND 4096),
    PRIMARY KEY (sender, random_id),
    CHECK (sender <> recipient)
);
-- Both fan-out rows and both pts increments commit alongside the message.
CREATE TABLE inbox (
    owner_id bigint NOT NULL REFERENCES accounts,
    pts integer NOT NULL CHECK (pts > 0),
    peer bigint NOT NULL REFERENCES accounts,
    sender bigint NOT NULL,
    random_id bigint NOT NULL,
    PRIMARY KEY (owner_id, pts),
    UNIQUE (owner_id, sender, random_id),
    FOREIGN KEY (sender, random_id) REFERENCES messages
);
CREATE INDEX inbox_history ON inbox(owner_id, peer, pts DESC);
CREATE TABLE audit (
    at timestamptz NOT NULL DEFAULT clock_timestamp(),
    account_id bigint NOT NULL REFERENCES accounts,
    action text NOT NULL
);
