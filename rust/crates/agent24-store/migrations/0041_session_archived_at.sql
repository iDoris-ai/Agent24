-- R-29: archive time lives on the session. NULL means the session is active.
ALTER TABLE sessions ADD COLUMN archived_at TEXT;
