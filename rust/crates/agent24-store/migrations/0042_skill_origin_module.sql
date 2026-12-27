-- Reinsert under the original table name so SQLite can resolve existing
-- pointers, evaluations, history and run pins within this transaction.
PRAGMA defer_foreign_keys = ON;
CREATE TEMP TABLE saved_skill_revisions AS SELECT * FROM skill_revision;
DROP TABLE skill_revision;

CREATE TABLE skill_revision (
    revision_id    TEXT NOT NULL PRIMARY KEY CHECK (revision_id <> ''),
    skill_id       TEXT NOT NULL CHECK (skill_id <> ''),
    origin         TEXT NOT NULL CHECK (origin IN ('user', 'imported', 'module')),
    semver         TEXT NOT NULL CHECK (semver <> ''),
    kind           TEXT NOT NULL CHECK (kind IN ('body', 'evals')),
    content_digest TEXT NOT NULL CHECK (content_digest <> ''),
    content        BLOB NOT NULL,
    created_at     TEXT NOT NULL CHECK (created_at <> ''),
    package_name   TEXT CHECK (package_name IS NULL OR (origin = 'module' AND package_name <> ''))
);

INSERT INTO skill_revision (
    revision_id, skill_id, origin, semver, kind, content_digest, content, created_at
)
SELECT revision_id, skill_id, origin, semver, kind, content_digest, content, created_at
FROM saved_skill_revisions;
DROP TABLE saved_skill_revisions;

-- NULL package names must still deduplicate user and imported revisions.
CREATE UNIQUE INDEX idx_skill_revision_version
    ON skill_revision (skill_id, origin, semver, kind, coalesce(package_name, ''));
CREATE UNIQUE INDEX idx_skill_revision_content
    ON skill_revision (skill_id, origin, kind, content_digest, coalesce(package_name, ''));
