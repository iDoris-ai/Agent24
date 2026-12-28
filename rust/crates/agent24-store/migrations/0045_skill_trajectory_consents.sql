CREATE TABLE skill_trajectory_consents (
    skill_id     TEXT PRIMARY KEY NOT NULL,
    purpose      TEXT NOT NULL,
    risk_version INTEGER NOT NULL,
    granted_at   TEXT NOT NULL
);
