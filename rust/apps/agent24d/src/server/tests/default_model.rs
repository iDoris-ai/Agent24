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

    async fn memory_state() -> (AppState, String, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let kv = agent24_memory::KvStore::open(&dir.path().join("memory.db"))
            .await
            .unwrap();
        let (mut state, host) = capability_state().await;
        state.memory_kv = Some(kv);
        state.router.set_default_model("EnvFallback");
        (state, host, dir)
    }

    #[tokio::test]
    async fn put_default_model_saves_and_takes_effect_then_survives_reopen() {
        let (state, host, dir) = memory_state().await;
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
        let (state, _host, _dir) = memory_state().await;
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
        let (state, host, _dir) = memory_state().await;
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
        let (host_state, host, _) = memory_state().await;
        let app = build_router(host_state);

        let legacy = build_router(state().await);
        let legacy_res = put_default(&legacy, "testtoken", r#"{"model":"Qwen3-30B"}"#).await;
        assert_eq!(legacy_res.status(), StatusCode::FORBIDDEN);

        let host_ok = put_default(&app, &host, r#"{"model":"Qwen3-30B"}"#).await;
        assert_eq!(host_ok.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn put_default_model_is_unavailable_without_a_memory_base() {
        let (state, host) = capability_state().await;
        assert!(state.memory_kv.is_none());
        let app = build_router(state);
        let res = put_default(&app, &host, r#"{"model":"Qwen3-30B"}"#).await;
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body_json(res).await["error"]["code"],
            "default_model_unavailable"
        );
    }


    fn models_request(uri: &str, bearer: &str) -> Request<Body> {
        Request::builder()
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
            .body(Body::empty())
            .unwrap()
    }

    async fn get_models(app: &axum::Router, bearer: &str) -> serde_json::Value {
        let listed = app
            .clone()
            .oneshot(models_request("/api/v1/models", bearer))
            .await
            .unwrap();
        assert_eq!(listed.status(), StatusCode::OK);
        body_json(listed).await
    }

    async fn saved_default(kv: &agent24_memory::KvStore) -> Option<String> {
        kv.fetch::<crate::default_model::SavedDefaultChatModel>(
            crate::default_model::NAMESPACE,
            crate::default_model::KEY,
        )
        .await
        .unwrap()
        .map(|saved| saved.model)
    }

    /// What the fake model gateway answers and what it was sent.
    #[derive(Default)]
    struct FakeGateway {
        /// The daily role's `bound_model`.
        daily: Option<String>,
        /// Bodies of every `PUT /admin/api/v1/roles/daily`.
        puts: Vec<serde_json::Value>,
        /// When set, every PUT is refused with this status and body.
        refuse_put: Option<(u16, serde_json::Value)>,
        /// What the kv held when each PUT arrived.
        kv_at_put: Vec<Option<String>>,
        kv: Option<agent24_memory::KvStore>,
    }

    type Fake = std::sync::Arc<tokio::sync::Mutex<FakeGateway>>;

    struct FakeSource(String);

    impl agent24_models::GatewaySource for FakeSource {
        fn current(&self) -> agent24_models::GatewayTarget {
            agent24_models::GatewayTarget::Ready {
                base_url: self.0.clone(),
                authorization: None,
                label: "fake-gateway".into(),
            }
        }
    }

    const FAKE_RECOMMENDATION: &str =
        r#"{"role":"chat","model_id":"rec-model","installed":true,"extra":{"kept":[1,2]}}"#;

    /// A loopback model gateway answering roles, the daily switch, the chat
    /// recommendation and the local model list; published on `router`.
    async fn fake_gateway(router: &ModelRouter, fake: Fake) {
        use axum::extract::State as S;
        use axum::response::IntoResponse as _;
        let roles = |S(fake): S<Fake>| async move {
            let daily = fake.lock().await.daily.clone();
            axum::Json(serde_json::json!([
                {"role": "daily", "aliases": ["x/daily"], "bound_model": daily},
                {"role": "deep", "aliases": ["x/deep"], "bound_model": "deep-model"},
                {"role": "embed", "aliases": ["x/embed"], "bound_model": null},
            ]))
        };
        let switch = |S(fake): S<Fake>, axum::Json(body): axum::Json<serde_json::Value>| async move {
            let mut g = fake.lock().await;
            g.puts.push(body.clone());
            let held = match g.kv.clone() {
                Some(kv) => saved_default(&kv).await,
                None => None,
            };
            g.kv_at_put.push(held);
            if let Some((status, reply)) = g.refuse_put.clone() {
                return (StatusCode::from_u16(status).unwrap(), axum::Json(reply)).into_response();
            }
            let model = body["model"].as_str().unwrap().to_owned();
            let previous = g.daily.replace(model.clone());
            axum::Json(serde_json::json!({
                "role": "daily", "model": model, "previous": previous,
                "already_loaded": false, "load_ms": 1,
            }))
            .into_response()
        };
        let app = axum::Router::new()
            .route("/admin/api/v1/roles", axum::routing::get(roles))
            .route("/admin/api/v1/roles/daily", axum::routing::put(switch))
            .route(
                "/v1/recommendation",
                axum::routing::get(|| async {
                    axum::Json(serde_json::from_str::<serde_json::Value>(FAKE_RECOMMENDATION).unwrap())
                }),
            )
            .route(
                "/v1/models/local",
                axum::routing::get(|| async {
                    axum::Json(serde_json::json!({"models": [{"id": "local-a"}]}))
                }),
            )
            .with_state(fake);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        router.replace_gateway(
            agent24_models::ModelGateway::from_source(std::sync::Arc::new(FakeSource(format!(
                "http://{addr}"
            ))))
            .unwrap(),
        );
    }

    /// A host-authorized state with a memory base and a fake gateway whose daily
    /// role is bound to `daily`.
    async fn gateway_state(
        daily: Option<&str>,
    ) -> (AppState, String, tempfile::TempDir, Fake, agent24_memory::KvStore) {
        let (state, host, dir) = memory_state().await;
        let kv = state.memory_kv.clone().unwrap();
        let fake: Fake = std::sync::Arc::new(tokio::sync::Mutex::new(FakeGateway {
            daily: daily.map(str::to_owned),
            kv: Some(kv.clone()),
            ..FakeGateway::default()
        }));
        fake_gateway(&state.router, fake.clone()).await;
        (state, host, dir, fake, kv)
    }

    /// SW-4: the daily role is switched first; the choice is saved only after.
    #[tokio::test]
    async fn put_default_switches_daily_before_saving() {
        let (state, host, _dir, fake, kv) = gateway_state(Some("old-model")).await;
        crate::default_model::store_default(&kv, "old-model").await.unwrap();
        let router = state.router.clone();
        let app = build_router(state);
        let res = put_default(&app, &host, r#"{"model":"new-model"}"#).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(body_json(res).await["model"], "new-model");
        let g = fake.lock().await;
        assert_eq!(g.puts, vec![serde_json::json!({"model": "new-model"})]);
        assert_eq!(g.kv_at_put, vec![Some("old-model".to_owned())], "saved before the switch");
        assert_eq!(g.daily.as_deref(), Some("new-model"));
        drop(g);
        assert_eq!(saved_default(&kv).await.as_deref(), Some("new-model"));
        assert_eq!(router.default_model().as_deref(), Some("new-model"));
        assert_eq!(get_models(&app, &host).await["default_model"], "new-model");
    }

    /// A refused switch leaves the saved choice and the router as they were and
    /// answers the gateway's status and code.
    #[tokio::test]
    async fn a_refused_switch_saves_nothing_and_reports_why() {
        let envelope = |t: &str| {
            serde_json::json!({"error": {"type": t, "reason_code": t, "remediation": "x"}})
        };
        for (status, wire, want_status, want_code) in [
            (400, "model_not_installed", StatusCode::BAD_REQUEST, "model_not_installed"),
            (409, "role_switch_in_progress", StatusCode::CONFLICT, "busy"),
        ] {
            let (state, host, _dir, fake, kv) = gateway_state(Some("old-model")).await;
            crate::default_model::store_default(&kv, "old-model").await.unwrap();
            fake.lock().await.refuse_put = Some((status, envelope(wire)));
            let router = state.router.clone();
            let app = build_router(state);
            let res = put_default(&app, &host, r#"{"model":"new-model"}"#).await;
            assert_eq!(res.status(), want_status, "{wire}");
            assert_eq!(body_json(res).await["error"]["code"], want_code, "{wire}");
            assert_eq!(fake.lock().await.puts.len(), 1, "{wire}");
            assert_eq!(saved_default(&kv).await.as_deref(), Some("old-model"), "{wire}");
            assert_eq!(router.default_model().as_deref(), Some("EnvFallback"), "{wire}");
        }
    }

    /// Already bound: no switch is sent, the choice is still saved.
    #[tokio::test]
    async fn put_default_skips_the_switch_when_daily_is_already_that_model() {
        let (state, host, _dir, fake, kv) = gateway_state(Some("same-model")).await;
        let router = state.router.clone();
        let app = build_router(state);
        let res = put_default(&app, &host, r#"{"model":"same-model"}"#).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert!(fake.lock().await.puts.is_empty());
        assert_eq!(saved_default(&kv).await.as_deref(), Some("same-model"));
        assert_eq!(router.default_model().as_deref(), Some("same-model"));
    }

    /// Through the gateway `default_model` is the daily role's binding, not the
    /// router's (possibly stale) default; nothing bound → null.
    #[tokio::test]
    async fn get_models_reports_the_daily_binding() {
        let (state, host, _dir, fake, _kv) = gateway_state(Some("bound-daily")).await;
        state.router.set_default_model("stale-router-default");
        let app = build_router(state);
        assert_eq!(get_models(&app, &host).await["default_model"], "bound-daily");
        fake.lock().await.daily = None;
        assert!(get_models(&app, &host).await["default_model"].is_null());
    }

    /// A gateway that cannot be reached never lets the router default stand in.
    #[tokio::test]
    async fn get_models_default_is_null_when_the_gateway_is_unavailable() {
        let (state, bearer, _dir) = memory_state().await;
        state.router.set_default_model("stale-router-default");
        state.router.block_gateway("unavailable: no_provider");
        let app = build_router(state);
        assert!(get_models(&app, &bearer).await["default_model"].is_null());
    }

    #[tokio::test]
    async fn recommendation_rejects_other_roles_and_is_unavailable_without_a_provider() {
        let app = build_router(state().await);
        let rejected = app
            .clone()
            .oneshot(models_request("/api/v1/models/recommendation?role=vision", "testtoken"))
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
        let missing_role = app
            .clone()
            .oneshot(models_request("/api/v1/models/recommendation", "testtoken"))
            .await
            .unwrap();
        assert_eq!(missing_role.status(), StatusCode::BAD_REQUEST);
        let response = app
            .clone()
            .oneshot(models_request("/api/v1/models/recommendation?role=chat", "testtoken"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["status"], "unavailable");
        assert!(body["source"].is_null());
        assert!(body["recommendation"].is_null());
        let local = app
            .oneshot(models_request("/api/v1/models/local", "testtoken"))
            .await
            .unwrap();
        let local = body_json(local).await;
        assert!(local["models"].is_null() && local["source"].is_null(), "{local}");
    }

    /// The gateway's documents pass through untouched. `source` names the
    /// component providing the gateway, and is null when no lock provides it.
    #[tokio::test]
    async fn recommendation_and_local_models_pass_the_gateway_answer_through() {
        let want: serde_json::Value = serde_json::from_str(FAKE_RECOMMENDATION).unwrap();
        let dir = tempfile::tempdir().unwrap();
        for (registry, want_source) in [
            // No lock provides the gateway (iDoris has no asset here either).
            (agent24_components::ResidentRegistry::default(), serde_json::Value::Null),
            (crate::component_lifecycle::registry_without_assets(), serde_json::Value::Null),
            // iDoris's lock, on a platform it has an asset for: it is the provider.
            (
                crate::component_lifecycle::registry_on("darwin-arm64", dir.path().join("components")),
                serde_json::json!("idoris"),
            ),
        ] {
            let mut state = state().await;
            state.resident_components = std::sync::Arc::new(registry);
            let fake: Fake = std::sync::Arc::default();
            fake_gateway(&state.router, fake).await;
            let app = build_router(state);
            let response = app
                .clone()
                .oneshot(models_request("/api/v1/models/recommendation?role=chat", "testtoken"))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = body_json(response).await;
            assert_eq!(body["status"], "ready", "{body}");
            assert_eq!(body["source"], want_source, "{body}");
            assert_eq!(body["recommendation"], want, "{body}");
            let local = app
                .oneshot(models_request("/api/v1/models/local", "testtoken"))
                .await
                .unwrap();
            let local = body_json(local).await;
            assert_eq!(local["models"][0]["id"], "local-a", "{local}");
            assert_eq!(local["source"], want_source, "{local}");
        }
    }
