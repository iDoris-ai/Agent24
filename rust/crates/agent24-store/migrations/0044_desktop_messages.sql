-- A desktop question can be committed before any answer or model run exists.
CREATE TABLE desktop_messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX desktop_messages_session ON desktop_messages(session_id, id);

-- Only /chat records its sources on the session instead of per-run tags.
ALTER TABLE runs ADD COLUMN session_chat INTEGER NOT NULL DEFAULT 0;
