-- One result label per run. No caller reads this table yet.
-- `delivery` is a JSON receipt, null when there is none.
-- A human label is not replaced by a later implicit signal. That guard is
-- in `upsert_run_outcome`, not in a trigger here.
-- `redo_of_run_id` is only an id the caller stored. It is not a foreign key.
CREATE TABLE run_outcomes (
    run_id         TEXT PRIMARY KEY NOT NULL REFERENCES runs(id),
    verdict        TEXT CHECK (verdict IS NULL OR verdict IN ('adopted', 'modified', 'returned')),
    verdict_source TEXT NOT NULL CHECK (verdict_source IN ('human', 'implicit')),
    delivery       TEXT,
    redo_of_run_id TEXT,
    note           TEXT,
    updated_at     TEXT NOT NULL
);
