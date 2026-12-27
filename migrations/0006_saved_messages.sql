-- Self-messages share the normal message journal. The account UPDATE in
-- rpc::send advances one row, so a self-send has exactly one inbox entry.
ALTER TABLE messages DROP CONSTRAINT messages_check;
