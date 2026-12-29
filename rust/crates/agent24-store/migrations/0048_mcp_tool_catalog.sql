-- D③-S2: the last successful `tools/list` of each configured MCP server.
--
-- The daemon registers a server's tools from this row at startup and starts
-- the server's process only when one of them is first called. A row is used
-- only while `server_identity` (see `agent24_mcp::fingerprint::server_identity`)
-- still matches the server's entry in `mcp.json`; any change to its command,
-- arguments, environment or target arguments makes the row stale, and the
-- server is then connected in the background as if nothing were cached.
--
-- `tools` is a JSON array of `{name, description, inputSchema, fingerprint}`,
-- one entry per tool, in the order the server listed them.
CREATE TABLE mcp_tool_catalog (
    server          TEXT PRIMARY KEY,
    server_identity TEXT NOT NULL,
    tools           TEXT NOT NULL,
    listed_at       TEXT NOT NULL
);
