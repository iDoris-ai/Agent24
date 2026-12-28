-- Keep the implicit conversation independent of edits to the action.
ALTER TABLE schedules ADD COLUMN default_session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL;
