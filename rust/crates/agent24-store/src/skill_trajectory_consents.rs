use super::{Result, Store, StoreError};

impl Store {
    /// A changed purpose or risk notice requires fresh consent.
    pub async fn trajectory_consent_at(
        &self,
        skill_id: &str,
        purpose: &str,
        risk_version: i64,
    ) -> Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT granted_at FROM skill_trajectory_consents \
             WHERE skill_id = ? AND purpose = ? AND risk_version = ?",
        )
        .bind(skill_id)
        .bind(purpose)
        .bind(risk_version)
        .fetch_optional(self.pool())
        .await?)
    }

    pub async fn grant_trajectory_consent(
        &self,
        skill_id: &str,
        purpose: &str,
        risk_version: i64,
    ) -> Result<String> {
        sqlx::query_scalar(
            "INSERT INTO skill_trajectory_consents (skill_id, purpose, risk_version, granted_at) \
             SELECT ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
             WHERE EXISTS (SELECT 1 FROM skill_revision WHERE skill_id = ?) \
             ON CONFLICT(skill_id) DO UPDATE SET purpose = excluded.purpose, \
             risk_version = excluded.risk_version, granted_at = excluded.granted_at \
             RETURNING granted_at",
        )
        .bind(skill_id)
        .bind(purpose)
        .bind(risk_version)
        .bind(skill_id)
        .fetch_optional(self.pool())
        .await?
        .ok_or_else(|| StoreError::NotFound(format!("skill {skill_id}")))
    }

    pub async fn revoke_trajectory_consent(&self, skill_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM skill_trajectory_consents WHERE skill_id = ?")
            .bind(skill_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }
}
