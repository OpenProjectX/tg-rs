-- Dedicated positive peer range, well within Telegram's 52-bit identifiers.
CREATE SEQUENCE bot_ids AS bigint START 1000000000000 MAXVALUE 1999999999999;
CREATE TABLE app_admins (account bigint PRIMARY KEY REFERENCES accounts);
CREATE TABLE app_groups (
 account bigint REFERENCES accounts, group_dn text NOT NULL, PRIMARY KEY(account,group_dn)
);
CREATE TABLE bots (
 id bigint PRIMARY KEY REFERENCES accounts CHECK(id BETWEEN 1000000000000 AND 1999999999999),
 owner_id bigint NOT NULL REFERENCES accounts, username text UNIQUE NOT NULL,
 digest bytea UNIQUE NOT NULL CHECK(octet_length(digest)=32),
 webhook text NOT NULL DEFAULT '', hook_secret text NOT NULL DEFAULT '',
 next_update bigint NOT NULL DEFAULT 0, last_error bigint,
 approval boolean NOT NULL DEFAULT false, files boolean NOT NULL DEFAULT false,
 proactive boolean NOT NULL DEFAULT false, active boolean NOT NULL DEFAULT true
);
CREATE INDEX bot_owner ON bots(owner_id);
CREATE TABLE app_policy (
 bot bigint REFERENCES bots, group_dn text NOT NULL, auto_install boolean NOT NULL,
 PRIMARY KEY(bot,group_dn)
);
CREATE TABLE app_access (
 bot bigint REFERENCES bots, account bigint REFERENCES accounts,
 status text NOT NULL CHECK(status IN ('active','pending','rejected','stopped')),
 PRIMARY KEY(bot,account)
);
CREATE TABLE bot_destinations (bot bigint REFERENCES bots, url text NOT NULL, PRIMARY KEY(bot,url));
CREATE TABLE bot_queue (
 bot bigint REFERENCES bots, id bigint NOT NULL, payload jsonb NOT NULL,
 created timestamptz NOT NULL DEFAULT now(), due timestamptz DEFAULT now(),
 attempts int NOT NULL DEFAULT 0, PRIMARY KEY(bot,id)
);
CREATE INDEX queue_expiry ON bot_queue(created);
CREATE TABLE bot_callbacks (
 id text PRIMARY KEY, bot bigint REFERENCES bots, account bigint REFERENCES accounts,
 created timestamptz NOT NULL DEFAULT now(), answered boolean NOT NULL DEFAULT false
);
CREATE INDEX callback_expiry ON bot_callbacks(created);
ALTER TABLE messages ADD COLUMN keyboard jsonb;
CREATE TABLE bot_audit (
 event bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, at timestamptz DEFAULT now(),
 actor bigint NOT NULL REFERENCES accounts, bot bigint REFERENCES bots,
 target bigint REFERENCES accounts, action text NOT NULL
);
CREATE INDEX bot_audit_events ON bot_audit(bot,event);
CREATE VIEW app_permissions AS
 SELECT b.id bot,a.id account,b.files,b.proactive,b.approval,
 (x.status='active' OR (x.status IS NULL AND coalesce(g.auto_install,false))) IS TRUE installed,
 coalesce(x.status='pending',false) pending
 FROM bots b JOIN accounts service ON service.id=b.id JOIN accounts a ON a.issuer=service.issuer
 JOIN accounts owner ON owner.id=b.owner_id
 LEFT JOIN app_access x ON x.bot=b.id AND x.account=a.id
 LEFT JOIN LATERAL (
   SELECT bool_or(p.auto_install) auto_install FROM app_policy p JOIN app_groups m USING(group_dn)
   WHERE p.bot=b.id AND m.account=a.id
 ) g ON true
 WHERE a.id<1000000000000 AND b.active AND service.enabled AND owner.enabled AND owner.directory_active
 AND a.enabled AND a.directory_active
 AND (g.auto_install IS NOT NULL OR NOT EXISTS(SELECT FROM app_policy p WHERE p.bot=b.id));
CREATE OR REPLACE VIEW timeline AS
SELECT i.owner_id,i.pts,i.peer,m.sender,m.recipient,m.sent_at,m.body,a.display_name,
 (SELECT pts FROM live_inbox WHERE owner_id=i.owner_id AND sender=m.reply_sender AND random_id=m.reply_random) reply,
 m.edited,
 (SELECT emoji FROM reactions WHERE sender=m.sender AND random_id=m.random_id AND actor=i.owner_id) mine,
 ARRAY(SELECT emoji FROM reactions WHERE sender=m.sender AND random_id=m.random_id AND actor=i.peer AND actor<>i.owner_id) theirs,
 NULL::text title,0 AS participants,m.keyboard
 FROM live_inbox i JOIN messages m USING(sender,random_id) JOIN accounts a ON i.peer=a.id
UNION ALL
SELECT g.owner_id,g.pts,-g.room,p.sender,-g.room,p.sent_at,p.body,a.display_name,
 (SELECT pts FROM live_delivery WHERE room=g.room AND owner_id=g.owner_id AND post_id=p.reply_post),p.edited,
 (SELECT emoji FROM group_reactions WHERE room=g.room AND post_id=g.post_id AND actor=g.owner_id),
 ARRAY(SELECT emoji FROM group_reactions WHERE room=g.room AND post_id=g.post_id AND actor<>g.owner_id),r.title,(SELECT count(*)::int FROM members WHERE room=g.room),NULL::jsonb
 FROM live_delivery g JOIN posts p ON p.room=g.room AND p.id=g.post_id
 JOIN members b ON g.room=b.room AND g.owner_id=b.member
 JOIN accounts a ON a.id=p.sender JOIN rooms r ON r.id=g.room;
ALTER TABLE files ADD COLUMN photo_width int, ADD COLUMN photo_height int;
-- Optional volume quotas for deployments using local media storage.
CREATE TABLE media_usage(owner_id bigint PRIMARY KEY, used bigint NOT NULL);
ALTER TABLE bots ADD COLUMN allowed_updates text[] NOT NULL DEFAULT '{}';
ALTER TABLE bot_queue ADD COLUMN account bigint NOT NULL REFERENCES accounts;
CREATE INDEX bot_queue_user ON bot_queue(bot,account);
CREATE VIEW eligible_updates AS
 SELECT q.* FROM bot_queue q JOIN app_permissions p USING(bot,account)
 WHERE p.installed AND q.created>now()-interval '24 hours';
