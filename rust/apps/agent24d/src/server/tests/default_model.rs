    async fn put_default(
        app: &axum::Router,
        bearer: &str,
        body: &str,
    ) -> axum::response::Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/v1/models/default")
                    .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn memory_state() -> (AppState, String, String, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let kv = agent24_memory::KvStore::open(&dir.path().join("memory.db"))
            .await
            .unwrap();
        let (mut state, host, creative) = capability_state().await;
        state.memory_kv = Some(kv);
        state.router.set_default_model("EnvFallback");
        (state, host, creative, dir)
    }

    #[tokio::test]
    async fn put_default_model_saves_and_takes_effect_then_survives_reopen() {
        let (state, host, _creative, dir) = memory_state().await;
        let router = std::sync::Arc::clone(&state.router);
        let app = build_router(state);
        let saved = put_default(&app, &host, r#"{"model":"  Qwen3-30B  "}"#).await;
        assert_eq!(saved.status(), StatusCode::OK);
        assert_eq!(body_json(saved).await["model"], "Qwen3-30B");
        assert_eq!(router.default_model().as_deref(), Some("Qwen3-30B"));

        let listed = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/models")
                    .header(header::AUTHORIZATION, format!("Bearer {host}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(listed.status(), StatusCode::OK);
        assert_eq!(body_json(listed).await["default_model"], "Qwen3-30B");

        let reopened = agent24_memory::KvStore::open(&dir.path().join("memory.db"))
            .await
            .unwrap();
        let fresh = ModelRouter::with_defaults(vec![]);
        fresh.set_default_model("EnvFallback");
        crate::default_model::apply_saved(&fresh, &reopened).await;
        assert_eq!(fresh.default_model().as_deref(), Some("Qwen3-30B"));
    }

    /// 0.7.13: the desktop gave up after 30 s while a 15B model was still
    /// loading. The handler was dropped with it, so the choice was never saved
    /// although iDoris had already moved.
    #[tokio::test]
    async fn put_default_model_still_saves_when_the_caller_hangs_up() {
        let (state, _host, _creative, _dir) = memory_state().await;
        let kv = state.memory_kv.clone().unwrap();
        let router = std::sync::Arc::clone(&state.router);
        let call = crate::routes::put_default_model(
            axum::extract::State(state),
            Ok(axum::Json(crate::routes::PutDefaultModelBody {
                model: "Qwen3-30B".into(),
            })),
        );
        {
            let mut call = std::pin::pin!(call);
            let _ = futures::poll!(call.as_mut());
        }
        for _ in 0..200 {
            if router.default_model().as_deref() == Some("Qwen3-30B") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(router.default_model().as_deref(), Some("Qwen3-30B"));
        let saved = kv
            .fetch::<crate::default_model::SavedDefaultChatModel>(
                crate::default_model::NAMESPACE,
                crate::default_model::KEY,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.model, "Qwen3-30B");
    }

    #[tokio::test]
    async fn put_default_model_rejects_invalid_ids() {
        let (state, host, _, _dir) = memory_state().await;
        let app = build_router(state);
        for body in [
            "{}",
            r#"{"model":""}"#,
            r#"{"model":"   "}"#,
            &format!(r#"{{"model":"{}"}}"#, "m".repeat(121)),
            &format!(r#"{{"model":"{}"}}"#, "m".repeat(129)),
            "{\"model\":\"ab\\u0001c\"}",
            "{\"model\":\"ab\\u200bc\"}",
        ] {
            let res = put_default(&app, &host, body).await;
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body_json(res).await["error"]["code"], "invalid_request");
        }
    }

    #[tokio::test]
    async fn put_default_model_refuses_non_host_audiences() {
        let (host_state, host, creative, _) = memory_state().await;
        let app = build_router(host_state);
        let creative_res = put_default(&app, &creative, r#"{"model":"Qwen3-30B"}"#).await;
        assert_eq!(creative_res.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            body_json(creative_res).await["error"]["code"],
            "forbidden"
        );

        let legacy = build_router(state().await);
        let legacy_res = put_default(&legacy, "testtoken", r#"{"model":"Qwen3-30B"}"#).await;
        assert_eq!(legacy_res.status(), StatusCode::FORBIDDEN);

        let host_ok = put_default(&app, &host, r#"{"model":"Qwen3-30B"}"#).await;
        assert_eq!(host_ok.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn put_default_model_is_unavailable_without_a_memory_base() {
        let (state, host, _) = capability_state().await;
        assert!(state.memory_kv.is_none());
        let app = build_router(state);
        let res = put_default(&app, &host, r#"{"model":"Qwen3-30B"}"#).await;
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body_json(res).await["error"]["code"],
            "default_model_unavailable"
        );
    }

    #[tokio::test]
    async fn recommendation_rejects_other_roles_and_is_unavailable_when_idoris_is_absent() {
        let app = build_router(state().await);
        let request = |uri: &str| {
            Request::builder()
                .uri(uri)
                .header(header::AUTHORIZATION, "Bearer testtoken")
                .body(Body::empty())
                .unwrap()
        };
        let rejected = app.clone().oneshot(request("/api/v1/models/recommendation?role=vision")).await.unwrap();
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
        let missing_role = app.clone().oneshot(request("/api/v1/models/recommendation")).await.unwrap();
        assert_eq!(missing_role.status(), StatusCode::BAD_REQUEST);
        let response = app.clone().oneshot(request("/api/v1/models/recommendation?role=chat")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["status"], "unavailable");
        assert_eq!(body["reason"], "not_installed");
        assert!(body["recommendation"].is_null());
        assert!(!body.to_string().contains("Qwen3"), "{body}");
        let local = app.oneshot(request("/api/v1/models/local")).await.unwrap();
        assert_eq!(body_json(local).await["models"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn startup_seed_without_idoris_does_not_save_or_replace_default() {
        let dir = tempfile::tempdir().unwrap();
        let kv = agent24_memory::KvStore::open(&dir.path().join("seed.db")).await.unwrap();
        let router = std::sync::Arc::new(ModelRouter::with_defaults(vec![]));
        router.set_default_model("EnvDefault");
        crate::default_model::seed_from_idoris(std::sync::Arc::clone(&router), kv.clone(), None).await;
        assert_eq!(router.default_model().as_deref(), Some("EnvDefault"));
        assert!(kv.fetch::<crate::default_model::SavedDefaultChatModel>(
            crate::default_model::NAMESPACE, crate::default_model::KEY
        ).await.unwrap().is_none());
    }

    /// G1: without a recommendation nothing is saved and nothing is set on
    /// the router; the seed asks to be retried instead of inventing a model.
    #[tokio::test]
    async fn no_recommendation_leaves_the_default_unset_and_retries() {
        let dir = tempfile::tempdir().unwrap();
        let kv = agent24_memory::KvStore::open(&dir.path().join("seed-none.db")).await.unwrap();
        let router = ModelRouter::with_defaults(vec![]);
        let poll = crate::default_model::seed_from_recommendation(&router, &kv, None).await;
        assert_eq!(poll, crate::default_model::Poll::Retry);
        assert_eq!(router.default_model(), None);
        assert!(kv.fetch::<crate::default_model::SavedDefaultChatModel>(
            crate::default_model::NAMESPACE, crate::default_model::KEY
        ).await.unwrap().is_none());

        // Once iDoris answers, the same path saves its installed pick.
        let poll = crate::default_model::seed_from_recommendation(
            &router, &kv, Some(serde_json::json!({"model_id":"from-idoris", "installed":true})),
        ).await;
        assert_eq!(poll, crate::default_model::Poll::Settled);
        assert_eq!(router.default_model().as_deref(), Some("from-idoris"));
    }

    /// G1: first-run setup can outlast the old one-minute window. While the
    /// managed iDoris is not serving, the seed keeps waiting and saves nothing.
    #[tokio::test]
    async fn startup_seed_waits_for_idoris_instead_of_giving_up() {
        let dir = tempfile::tempdir().unwrap();
        let kv = agent24_memory::KvStore::open(&dir.path().join("seed-wait.db")).await.unwrap();
        let router = std::sync::Arc::new(ModelRouter::with_defaults(vec![]));
        let host = host_with_connection(dir.path(), router.clone(), Some("daily-model")).await;
        assert_ne!(
            host.status().await.state,
            agent24_idoris::idoris_host::State::Running
        );
        // Virtual time only around the wait: the store's pool needs real time.
        tokio::time::pause();
        let waited = tokio::time::timeout(
            std::time::Duration::from_secs(600),
            crate::default_model::seed_from_idoris(router.clone(), kv.clone(), Some(host)),
        )
        .await;
        tokio::time::resume();
        assert!(waited.is_err(), "the seed gave up before iDoris was serving");
        assert_eq!(router.default_model(), None);
        assert!(kv.fetch::<crate::default_model::SavedDefaultChatModel>(
            crate::default_model::NAMESPACE, crate::default_model::KEY
        ).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn installed_idoris_recommendation_seeds_only_an_empty_default() {
        let dir = tempfile::tempdir().unwrap();
        let kv = agent24_memory::KvStore::open(&dir.path().join("seed-success.db"))
            .await
            .unwrap();
        let router = ModelRouter::with_defaults(vec![]);
        let recommendation = serde_json::json!({"model_id":"Qwen3.8-27B-OptiQ-4bit", "installed":true});
        let selected = crate::default_model::seed_recommendation(
            &kv, &recommendation,
        ).await.unwrap().unwrap();
        router.set_default_model(selected);
        assert_eq!(router.default_model().as_deref(), Some("Qwen3.8-27B-OptiQ-4bit"));
        assert_eq!(
            kv.fetch::<crate::default_model::SavedDefaultChatModel>(
                crate::default_model::NAMESPACE,
                crate::default_model::KEY,
            ).await.unwrap().unwrap().model,
            "Qwen3.8-27B-OptiQ-4bit",
        );

        crate::default_model::store_default(&kv, "UserChoice").await.unwrap();
        let ignored = crate::default_model::seed_recommendation(
            &kv, &recommendation,
        ).await.unwrap();
        assert!(ignored.is_none());
        assert_eq!(router.default_model().as_deref(), Some("Qwen3.8-27B-OptiQ-4bit"));
    }

    #[tokio::test]
    async fn uninstalled_recommendations_are_not_saved() {
        let dir = tempfile::tempdir().unwrap();
        let kv = agent24_memory::KvStore::open(&dir.path().join("seed-fallback.db"))
            .await
            .unwrap();
        for recommendation in [
            serde_json::json!({"model_id":"not-installed", "installed":false}),
            serde_json::json!({"model_id":null, "installed":false}),
        ] {
            assert!(crate::default_model::seed_recommendation(
                &kv, &recommendation,
            ).await.unwrap().is_none());
        }
        assert!(kv.fetch::<crate::default_model::SavedDefaultChatModel>(
            crate::default_model::NAMESPACE, crate::default_model::KEY,
        ).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn put_default_connected_replaces_before_saving_and_preserves_value_on_failure() {
        use agent24_idoris::{idoris_host::{ConnectRequest, IdorisHost, Installation}, managed_idoris::ManagedIdoris};
        use std::sync::Arc;
        let (mut state, host, _creative, dir) = memory_state().await;
        let kv = state.memory_kv.clone().unwrap();
        crate::default_model::store_default(&kv, "old-model").await.unwrap();
        let managed = Arc::new(ManagedIdoris::new(state.router.clone(), dir.path().join("connection.json")).unwrap());
        let idoris = IdorisHost::system(dir.path().to_path_buf(), dir.path().to_path_buf(), managed, state.router.clone()).unwrap();
        let connection: ConnectRequest = serde_json::from_value(serde_json::json!({
            "source":"omlx", "endpoint":"http://127.0.0.1:3456/", "daily_model":"old-model", "deep_model":"deep-model", "core_reserved_bytes":0
        })).unwrap();
        idoris.record_installation(Installation {
        omlx_setup: None,
            connection: Some(connection),
            version: agent24_idoris::IdorisLock::embedded().tag.trim_start_matches('v').into(),
            release_dir: dir.path().join("missing-release"),
            archive_path: dir.path().join("archive.tar.gz"),
            components_dir: Some(dir.path().join("components")),
            key_id: Some("vk_fixture".into()), data_port: 23456, admin_port: 23457,
            roles: vec![agent24_idoris::setup::Role::Daily, agent24_idoris::setup::Role::Deep],
            core_reserved_bytes: Some(0), omlx_url: None, omlx_key_id: None,
            desired_running: false, verification: None, install_root: None, notarized_verified_at: None,
        }).await.unwrap();
        state.idoris_host = Some(idoris.clone());
        let router = state.router.clone();
        let app = build_router(state);
        let response = put_default(&app, &host, r#"{"model":"new-model"}"#).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body_json(response).await["error"]["code"], "not_installed");
        assert_eq!(kv.fetch::<crate::default_model::SavedDefaultChatModel>(crate::default_model::NAMESPACE, crate::default_model::KEY).await.unwrap().unwrap().model, "old-model");
        assert_eq!(router.default_model().as_deref(), Some("EnvFallback"));
        // A replace operation was attempted, rather than silently storing the id.
        let operations: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.path().join("operations.json")).unwrap()).unwrap();
        assert!(operations.to_string().contains("connect"));
    }

    #[tokio::test]
    async fn unavailable_daily_route_never_claims_a_saved_27b_model() {
        let (state, bearer, _, _dir) = memory_state().await;
        state.router.set_default_model(STALE_ROUTER_DEFAULT);
        state.router.block_gateway("idoris_unavailable");
        let body = get_models(&build_router(state), &bearer).await;
        assert!(body["default_model"].is_null());
    }

    const STALE_ROUTER_DEFAULT: &str = "Qwen3.6-27B-MLX-6bit";
    const EFFECTIVE_DAILY: &str = "Qwen3-0.6B-4bit";

    fn publish_gateway(router: &ModelRouter, origin: &str) {
        router.replace_gateway(
            agent24_models::ModelGateway::from_credentials(
                origin,
                zeroize::Zeroizing::new("idk_ui22_fixture".to_owned()),
            )
            .unwrap(),
        );
    }

    async fn host_with_connection(
        dir: &std::path::Path,
        router: std::sync::Arc<ModelRouter>,
        daily: Option<&str>,
    ) -> std::sync::Arc<agent24_idoris::idoris_host::IdorisHost> {
        use agent24_idoris::idoris_host::{IdorisHost, Installation};
        use agent24_idoris::managed_idoris::ManagedIdoris;
        let managed = std::sync::Arc::new(
            ManagedIdoris::new(router.clone(), dir.join("connection.json")).unwrap(),
        );
        let host = IdorisHost::system(dir.to_path_buf(), dir.to_path_buf(), managed, router).unwrap();
        let connection = daily.map(|model| {
            serde_json::from_value(serde_json::json!({
                "source": "omlx",
                "endpoint": "http://127.0.0.1:3456/",
                "daily_model": model,
                "deep_model": "deep-model",
                "core_reserved_bytes": 0
            }))
            .unwrap()
        });
        let roles = if daily.is_some() {
            vec![
                agent24_idoris::setup::Role::Daily,
                agent24_idoris::setup::Role::Deep,
            ]
        } else {
            Vec::new()
        };
        host.record_installation(Installation {
            omlx_setup: None,
            connection,
            version: agent24_idoris::IdorisLock::embedded()
                .tag
                .trim_start_matches('v')
                .into(),
            release_dir: dir.join("missing-release"),
            archive_path: dir.join("archive.tar.gz"),
            components_dir: Some(dir.join("components")),
            key_id: Some("vk_fixture".into()),
            data_port: 23456,
            admin_port: 23457,
            roles,
            core_reserved_bytes: Some(0),
            omlx_url: None,
            omlx_key_id: None,
            desired_running: false,
            verification: None,
            install_root: None,
            notarized_verified_at: None,
        })
        .await
        .unwrap();
        host
    }

    async fn get_models(app: &axum::Router, bearer: &str) -> serde_json::Value {
        let listed = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/models")
                    .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(listed.status(), StatusCode::OK);
        body_json(listed).await
    }

    /// v0.7.1: chat through iDoris is answered by the daily binding, but GET
    /// preferred the saved router default (the user's old 27B).
    #[tokio::test]
    async fn ui22_get_reports_effective_daily_not_stale_router_default() {
        let (mut state, bearer, _, dir) = memory_state().await;
        state.router.set_default_model(STALE_ROUTER_DEFAULT);
        publish_gateway(&state.router, "http://127.0.0.1:9/");
        let host =
            host_with_connection(dir.path(), state.router.clone(), Some(EFFECTIVE_DAILY)).await;
        assert_eq!(host.daily_model().await.as_deref(), Some(EFFECTIVE_DAILY));
        state.idoris_host = Some(host);
        let body = get_models(&build_router(state), &bearer).await;
        assert_eq!(
            body["default_model"], EFFECTIVE_DAILY,
            "stale router default must not win over the effective daily binding: {body}"
        );
    }


    #[tokio::test]
    async fn put_default_requires_an_effective_daily_binding() {
        let (mut state, bearer, _, dir) = memory_state().await;
        let router = state.router.clone();
        router.set_default_model(STALE_ROUTER_DEFAULT);
        publish_gateway(&router, "http://127.0.0.1:9/");
        state.idoris_host = Some(host_with_connection(dir.path(), router.clone(), None).await);
        let kv = state.memory_kv.clone().unwrap();
        let app = build_router(state);
        let response = put_default(&app, &bearer, r#"{"model":"Qwen3-0.6B-4bit"}"#).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(body_json(response).await["error"]["code"], "binding_not_effective");
        assert!(get_models(&app, &bearer).await["default_model"].is_null());
        assert_eq!(router.default_model().as_deref(), Some(STALE_ROUTER_DEFAULT));
        assert!(kv.fetch::<crate::default_model::SavedDefaultChatModel>(
            crate::default_model::NAMESPACE, crate::default_model::KEY,
        ).await.unwrap().is_none());
    }
