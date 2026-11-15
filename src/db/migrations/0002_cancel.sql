-- Set by `tide dev cancel`. The dispatcher acts on it on its next pass.
ALTER TABLE runs ADD COLUMN cancel_requested INTEGER NOT NULL DEFAULT 0;
