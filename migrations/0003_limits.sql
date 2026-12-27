-- Fixed window, serialized with the sender's row lock across replicas.
ALTER TABLE accounts ADD COLUMN send_window bigint NOT NULL DEFAULT 0;
ALTER TABLE accounts ADD COLUMN sends integer NOT NULL DEFAULT 0;
