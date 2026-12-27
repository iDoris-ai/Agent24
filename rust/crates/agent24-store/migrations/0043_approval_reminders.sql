ALTER TABLE approvals ADD COLUMN reminders_sent INTEGER NOT NULL DEFAULT 0;
ALTER TABLE approvals ADD COLUMN dormant_at TEXT;

-- Keep the original module grant private and consume it once on settlement.
CREATE TABLE draft_bindings (
    approval_id TEXT PRIMARY KEY REFERENCES approvals(id) ON DELETE CASCADE,
    authorization_ref TEXT
);
