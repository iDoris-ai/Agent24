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

    /// The consent row and its audit entry commit together.
    pub async fn grant_trajectory_consent(
        &self,
        skill_id: &str,
        purpose: &str,
        risk_version: i64,
        actor: &str,
        now: &str,
    ) -> Result<String> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let at: String = sqlx::query_scalar(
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
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound(format!("skill {skill_id}")))?;
        let detail = serde_json::json!({ "skill_id": skill_id, "risk_version": risk_version });
        Self::append_verified_audit_tx(
            &mut tx,
            now,
            actor,
            "skill.trajectory_consent.grant",
            &detail,
        )
        .await?;
        tx.commit().await?;
        Ok(at)
    }

    /// Audited only when a consent was actually removed.
    pub async fn revoke_trajectory_consent(
        &self,
        skill_id: &str,
        actor: &str,
        now: &str,
    ) -> Result<()> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let removed = sqlx::query("DELETE FROM skill_trajectory_consents WHERE skill_id = ?")
            .bind(skill_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if removed > 0 {
            let detail = serde_json::json!({ "skill_id": skill_id });
            Self::append_verified_audit_tx(
                &mut tx,
                now,
                actor,
                "skill.trajectory_consent.revoke",
                &detail,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
