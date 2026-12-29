//! D③-S2: cached `tools/list` per MCP server. See `migrations/0048_mcp_tool_catalog.sql`.

use super::{Result, Store};

/// One server's cached tool list, exactly as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpCatalogRow {
    pub server: String,
    pub server_identity: String,
    /// JSON array; the daemon owns its shape.
    pub tools: String,
    pub listed_at: String,
}

impl Store {
    /// Every cached server list.
    pub async fn list_mcp_tool_catalog(&self) -> Result<Vec<McpCatalogRow>> {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT server, server_identity, tools, listed_at FROM mcp_tool_catalog \
             ORDER BY server ASC",
        )
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(server, server_identity, tools, listed_at)| McpCatalogRow {
                    server,
                    server_identity,
                    tools,
                    listed_at,
                },
            )
            .collect())
    }

    /// Replace one server's cached list.
    pub async fn put_mcp_tool_catalog(
        &self,
        server: &str,
        server_identity: &str,
        tools: &str,
        listed_at: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO mcp_tool_catalog (server, server_identity, tools, listed_at) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(server) DO UPDATE SET server_identity = excluded.server_identity, \
             tools = excluded.tools, listed_at = excluded.listed_at",
        )
        .bind(server)
        .bind(server_identity)
        .bind(tools)
        .bind(listed_at)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Drop one server's cached list.
    pub async fn delete_mcp_tool_catalog(&self, server: &str) -> Result<()> {
        sqlx::query("DELETE FROM mcp_tool_catalog WHERE server = ?")
            .bind(server)
            .execute(self.pool())
            .await?;
        Ok(())
    }
}
