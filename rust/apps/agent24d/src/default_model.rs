//! The daemon's saved default chat model.
//!
//! One row in the memory base's existing `kv` table (`daemon_settings` /
//! `default_chat_model`). There is no second settings store. The value is
//! applied onto the live [`ModelRouter`](agent24_models::router::ModelRouter)
//! at startup and again on every successful `PUT /api/v1/models/default`.

use agent24_memory::{KvStore, MemoryError};
use agent24_models::router::ModelRouter;
use serde::{Deserialize, Serialize};

pub(crate) const NAMESPACE: &str = "daemon_settings";
pub(crate) const KEY: &str = "default_chat_model";

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SavedDefaultChatModel {
    pub model: String,
}

/// Trimmed model id. Empty, longer than [`crate::capabilities::first_party::SHOWN_MAX_CHARS`]
/// (120), or any character [`crate::capabilities::first_party::hidden`] refuses
/// is rejected. The stored value is the trimmed id. An id the presence dialog
/// cannot show is not saved.
pub(crate) fn validate_model_id(raw: &str) -> Result<String, &'static str> {
    let model = raw.trim();
    if model.is_empty() {
        return Err("model is empty");
    }
    if model.chars().count() > crate::capabilities::first_party::SHOWN_MAX_CHARS {
        return Err("model is too long");
    }
    if model.chars().any(crate::capabilities::first_party::hidden) {
        return Err("model contains a character that cannot be shown");
    }
    Ok(model.to_owned())
}

/// `Ok` when the id can be shown. The shell gate returns this error as 400
/// before presence.
pub(crate) fn validate_put_body(bytes: &[u8]) -> Result<(), &'static str> {
    let parsed: crate::routes::PutDefaultModelBody =
        serde_json::from_slice(bytes).map_err(|_| "model is required")?;
    validate_model_id(&parsed.model).map(|_| ())
}

/// Saved value wins over whatever the router was built with. A missing row
/// leaves the router alone. A corrupt or invalid row is ignored so startup
/// still serves with the env or built-in default.
pub(crate) async fn apply_saved(router: &ModelRouter, kv: &KvStore) -> Option<String> {
    match kv.fetch::<SavedDefaultChatModel>(NAMESPACE, KEY).await {
        Ok(Some(saved)) => match validate_model_id(&saved.model) {
            Ok(model) => {
                router.set_default_model(model.clone());
                return Some(model);
            }
            Err(_) => {
                tracing::warn!("saved default chat model is invalid; keeping the startup default");
            }
        },
        Ok(None) => {}
        Err(_) => {
            tracing::warn!(
                "could not read the saved default chat model; keeping the startup default"
            );
        }
    }
    None
}

pub(crate) async fn store_default(kv: &KvStore, model: &str) -> Result<(), MemoryError> {
    kv.put(
        NAMESPACE,
        KEY,
        &SavedDefaultChatModel {
            model: model.to_owned(),
        },
    )
    .await
}

/// How often to ask iDoris, and for how long once it is serving. While it is
/// still installing or starting there is no recommendation to decide by, so
/// that wait is not bounded: the default is decided once iDoris serves. Until
/// then chat goes to iDoris's own daily binding; nothing is invented here.
const IDORIS_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
const IDORIS_POLL_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DefaultModelDecision {
    Keep,
    Use(String),
}

/// Decide whether the saved default should change.
///
/// `saved` is `None` when no default has ever been stored. `installed` is the
/// id list from iDoris `/v1/models/local` (HTTP, then `models local --json`);
/// `None` means that read failed, and an empty slice is not proof the saved
/// model is gone. A saved model is replaced only when the list is non-empty
/// and does not contain it. The model to use is the first recommendation entry
/// with `installed: true`, top level first, then `alternatives`.
pub(crate) fn decide_default_model(
    saved: Option<&str>,
    installed: Option<&[String]>,
    recommendation: &serde_json::Value,
) -> DefaultModelDecision {
    let Some(model) = first_installed_candidate(recommendation, saved) else {
        return DefaultModelDecision::Keep;
    };
    let Some(saved_id) = saved else {
        return DefaultModelDecision::Use(model);
    };
    match installed {
        Some(ids) if !ids.is_empty() && !ids.iter().any(|id| id == saved_id) => {
            DefaultModelDecision::Use(model)
        }
        _ => DefaultModelDecision::Keep,
    }
}

fn first_installed_candidate(
    recommendation: &serde_json::Value,
    current: Option<&str>,
) -> Option<String> {
    if let Some(model) = installed_model_id(recommendation, current) {
        return Some(model);
    }
    let alternatives = recommendation.get("alternatives")?.as_array()?;
    alternatives
        .iter()
        .find_map(|item| installed_model_id(item, current))
}

fn installed_model_id(item: &serde_json::Value, current: Option<&str>) -> Option<String> {
    if item.get("installed") != Some(&serde_json::Value::Bool(true)) {
        return None;
    }
    let model = validate_model_id(item.get("model_id")?.as_str()?).ok()?;
    if current == Some(model.as_str()) {
        return None;
    }
    Some(model)
}

/// Seed or repair the chat default from the local iDoris recommendation.
/// Best effort, from a background task at startup. It waits for iDoris to
/// serve (first-run setup can take minutes), then retries a miss for one minute.
pub(crate) async fn seed_from_idoris(
    router: std::sync::Arc<ModelRouter>,
    kv: KvStore,
    host: Option<std::sync::Arc<agent24_idoris::idoris_host::IdorisHost>>,
) {
    let Some(host) = host else {
        return;
    };
    // Starts when iDoris is first seen serving; cleared while it is not.
    let mut deadline = None;
    loop {
        if host.status().await.state == agent24_idoris::idoris_host::State::Running {
            let deadline =
                *deadline.get_or_insert_with(|| tokio::time::Instant::now() + IDORIS_POLL_WINDOW);
            if poll_idoris_default(&router, &kv, &host).await == Poll::Settled {
                return;
            }
            if tokio::time::Instant::now() + IDORIS_POLL_INTERVAL > deadline {
                tracing::warn!(
                    "gave up checking the default chat model against iDoris after one minute"
                );
                return;
            }
        } else {
            deadline = None;
        }
        tokio::time::sleep(IDORIS_POLL_INTERVAL).await;
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Poll {
    Settled,
    Retry,
}

async fn poll_idoris_default(
    router: &ModelRouter,
    kv: &KvStore,
    host: &std::sync::Arc<agent24_idoris::idoris_host::IdorisHost>,
) -> Poll {
    let saved = match kv.fetch::<SavedDefaultChatModel>(NAMESPACE, KEY).await {
        Ok(None) => return seed_when_empty(router, kv, host).await,
        Ok(Some(saved)) => match validate_model_id(&saved.model) {
            Ok(model) => model,
            Err(_) => return Poll::Settled,
        },
        Err(_) => return Poll::Settled,
    };
    let (recommendation, installed) =
        tokio::join!(read_recommendation(host), read_installed_ids(host));
    let Some(installed) = installed else {
        return Poll::Retry;
    };
    if installed.is_empty() || installed.iter().any(|id| id == &saved) {
        return Poll::Settled;
    }
    let Some(value) = recommendation else {
        return Poll::Retry;
    };
    match decide_default_model(Some(&saved), Some(&installed), &value) {
        DefaultModelDecision::Use(model) => {
            if !saved_model_is_still(kv, &saved).await {
                return Poll::Settled;
            }
            // Same order as `PUT /api/v1/models/default`: chat through iDoris
            // follows its daily binding, so that is moved first; the saved
            // value is written only once iDoris took the new model.
            if let Err(code) = host.replace_daily_model(&model).await {
                tracing::warn!(
                    "saved default chat model {saved} is no longer installed; iDoris did not take {model}: {code:?}"
                );
                // iDoris is usually still provisioning right after start.
                return if code == agent24_idoris::idoris_host::Code::Busy {
                    Poll::Retry
                } else {
                    Poll::Settled
                };
            }
            match store_default(kv, &model).await {
                Ok(()) => {
                    host.use_persisted_daily(model.clone());
                    router.set_default_model(model.clone());
                    router.release_ordinary_chat();
                    tracing::warn!(
                        "saved default chat model {saved} is no longer installed; switched the default to {model}"
                    );
                }
                Err(err) => tracing::warn!(
                    "saved default chat model {saved} is no longer installed; could not switch to {model}: {err}"
                ),
            }
        }
        DefaultModelDecision::Keep => tracing::warn!(
            "saved default chat model {saved} is no longer installed, and no installed model is available to replace it"
        ),
    }
    Poll::Settled
}

async fn saved_model_is_still(kv: &KvStore, saved: &str) -> bool {
    matches!(
        kv.fetch::<SavedDefaultChatModel>(NAMESPACE, KEY).await,
        Ok(Some(row)) if row.model == saved
    )
}

async fn seed_when_empty(
    router: &ModelRouter,
    kv: &KvStore,
    host: &agent24_idoris::idoris_host::IdorisHost,
) -> Poll {
    seed_from_recommendation(router, kv, read_recommendation(host).await).await
}

/// No recommendation (iDoris not answering) leaves the default unset and asks
/// to be retried; there is no built-in model to fall back to.
pub(crate) async fn seed_from_recommendation(
    router: &ModelRouter,
    kv: &KvStore,
    recommendation: Option<serde_json::Value>,
) -> Poll {
    let Some(value) = recommendation else {
        return Poll::Retry;
    };
    match seed_recommendation(kv, &value).await {
        Ok(Some(model)) => router.set_default_model(model),
        Ok(None) => {}
        Err(err) => tracing::warn!("could not seed default chat model from iDoris: {err}"),
    }
    Poll::Settled
}

/// The chat recommendation from iDoris's data API; its CLI is not asked.
async fn read_recommendation(
    host: &agent24_idoris::idoris_host::IdorisHost,
) -> Option<serde_json::Value> {
    host.read_data_json("/v1/recommendation?role=chat").await
}

/// Installed model ids. `None` when neither the data API nor the CLI answered
/// with the local-models document.
async fn read_installed_ids(host: &agent24_idoris::idoris_host::IdorisHost) -> Option<Vec<String>> {
    let value = if let Some(value) = host.read_data_json("/v1/models/local").await {
        value
    } else {
        host.read_model_cli(&["models", "local", "--json"]).await?
    };
    parse_installed_ids(&value)
}

fn parse_installed_ids(value: &serde_json::Value) -> Option<Vec<String>> {
    #[derive(Deserialize)]
    struct LocalModel {
        omlx_id: String,
    }
    #[derive(Deserialize)]
    struct LocalModels {
        models: Vec<LocalModel>,
    }
    let parsed = serde_json::from_value::<LocalModels>(value.clone()).ok()?;
    Some(
        parsed
            .models
            .into_iter()
            .map(|model| model.omlx_id)
            .collect(),
    )
}

pub(crate) async fn seed_recommendation(
    kv: &KvStore,
    recommendation: &serde_json::Value,
) -> Result<Option<String>, MemoryError> {
    if kv
        .fetch::<SavedDefaultChatModel>(NAMESPACE, KEY)
        .await?
        .is_some()
    {
        return Ok(None);
    }
    let DefaultModelDecision::Use(model) = decide_default_model(None, None, recommendation) else {
        return Ok(None);
    };
    store_default(kv, &model).await?;
    Ok(Some(model))
}

#[cfg(test)]
mod tests {
    use super::{DefaultModelDecision, decide_default_model};
    use serde_json::json;

    fn recommendation(installed: bool, alternatives: &[(&str, bool)]) -> serde_json::Value {
        json!({
            "model_id": "top-model",
            "installed": installed,
            "alternatives": alternatives
                .iter()
                .map(|(model_id, installed)| json!({"model_id": model_id, "installed": installed}))
                .collect::<Vec<_>>(),
        })
    }

    #[test]
    fn saved_model_that_is_still_installed_is_kept() {
        let installed = vec!["Qwen3.6-27B-MLX-6bit".to_string(), "other".to_string()];
        let decision = decide_default_model(
            Some("Qwen3.6-27B-MLX-6bit"),
            Some(&installed),
            &recommendation(true, &[("Qwen3-8B-4bit", true)]),
        );
        assert_eq!(decision, DefaultModelDecision::Keep);
    }

    #[test]
    fn missing_saved_model_is_replaced_by_the_first_installed_candidate() {
        let installed = vec!["Qwen3-8B-4bit".to_string()];
        let decision = decide_default_model(
            Some("Qwen3.6-27B-MLX-6bit"),
            Some(&installed),
            &recommendation(false, &[("not-installed", false), ("Qwen3-8B-4bit", true)]),
        );
        assert_eq!(
            decision,
            DefaultModelDecision::Use("Qwen3-8B-4bit".to_string())
        );
    }

    #[test]
    fn empty_or_missing_inventory_does_not_replace_a_saved_model() {
        let recommendation = recommendation(true, &[("Qwen3-8B-4bit", true)]);
        let empty: &[String] = &[];
        assert_eq!(
            decide_default_model(Some("Qwen3.6-27B-MLX-6bit"), Some(empty), &recommendation),
            DefaultModelDecision::Keep,
        );
        assert_eq!(
            decide_default_model(Some("Qwen3.6-27B-MLX-6bit"), None, &recommendation),
            DefaultModelDecision::Keep,
        );
    }

    #[test]
    fn missing_saved_model_without_an_installed_candidate_is_kept() {
        let installed = vec!["some-other-model".to_string()];
        let decision = decide_default_model(
            Some("Qwen3.6-27B-MLX-6bit"),
            Some(&installed),
            &recommendation(false, &[("also-missing", false)]),
        );
        assert_eq!(decision, DefaultModelDecision::Keep);
    }

    #[test]
    fn unsaved_default_uses_the_first_installed_alternative() {
        let decision = decide_default_model(
            None,
            None,
            &recommendation(
                false,
                &[
                    ("not-installed", false),
                    ("Qwen3-8B-4bit", true),
                    ("later", true),
                ],
            ),
        );
        assert_eq!(
            decision,
            DefaultModelDecision::Use("Qwen3-8B-4bit".to_string())
        );
    }
}
