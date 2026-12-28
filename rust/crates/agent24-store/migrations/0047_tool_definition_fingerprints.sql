-- D③-S1: a standing grant or a risk override given to an external MCP tool
-- holds only for the tool definition the user saw.
--
-- A tool that has a definition fingerprint (its name, description, input
-- schema, declared target argument, and the configuration of the server it
-- comes from) is matched on that fingerprint as well as on its name. Rows
-- written before this migration carry none, and for such a tool they no
-- longer match: the rows are kept, listed as stale, and the user is asked
-- again. Builtin and module tools have no fingerprint and match as before.

-- NULL for a tool without a fingerprint, and for every row older than this.
ALTER TABLE standing_grants ADD COLUMN tool_fingerprint TEXT;

-- What a glob rule in `risk_overrides` was confirmed for: one row per MCP
-- tool the pattern matched when the user wrote the rule. A tool the pattern
-- matches by name but that has no row here with its current fingerprint
-- keeps its declared class. Written only by the same user action that
-- writes `risk_overrides`.
CREATE TABLE risk_override_bindings (
    pattern     TEXT NOT NULL,
    tool        TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    PRIMARY KEY (pattern, tool)
);

-- The fingerprint the tool had when the approval was asked, and whether it
-- was asked because the definition changed under an earlier authorisation.
ALTER TABLE approvals ADD COLUMN tool_fingerprint TEXT;
ALTER TABLE approvals ADD COLUMN definition_changed INTEGER NOT NULL DEFAULT 0;
