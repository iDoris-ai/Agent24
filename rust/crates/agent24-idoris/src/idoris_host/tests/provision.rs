use super::*;
use crate::idoris_host::provision::*;
use crate::{keys::Keys, setup::SetupBudget};
use std::sync::atomic::AtomicUsize;

/// Bootstrap tests start a real iDoris fixture process group each; run
/// concurrently they race the supervisor's group reclaim and report a false
/// InstanceConflict. One at a time.
static BOOTSTRAP_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Default)]
struct Store {
    entries: SyncMutex<BTreeMap<String, Zeroizing<String>>>,
    fail_put: AtomicBool,
    missing_delete_is_error: AtomicBool,
    missing_deletes: AtomicUsize,
    lock_after_first_read: AtomicBool,
    reads: AtomicUsize,
}
impl Keychain for Store {
    fn get(&self, id: &str) -> Result<Zeroizing<String>, KeychainError> {
        if self.lock_after_first_read.load(Ordering::SeqCst)
            && self.reads.fetch_add(1, Ordering::SeqCst) > 0
        {
            return Err(KeychainError::KeychainLocked);
        }
        self.entries
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or(KeychainError::NotFound)
    }
    fn put(&self, id: &str, secret: &str) -> Result<(), KeychainError> {
        if self.fail_put.load(Ordering::SeqCst) {
            return Err(KeychainError::KeychainLocked);
        }
        self.entries
            .lock()
            .unwrap()
            .insert(id.into(), Zeroizing::new(secret.into()));
        Ok(())
    }
    fn delete(&self, id: &str) -> Result<(), KeychainError> {
        if self.entries.lock().unwrap().remove(id).is_none()
            && self.missing_delete_is_error.load(Ordering::SeqCst)
        {
            self.missing_deletes.fetch_add(1, Ordering::SeqCst);
            return Err(KeychainError::NotFound);
        }
        Ok(())
    }
}
struct Provision {
    record: Installation,
    lock: IdorisLock,
    gate: AtomicBool,
    downloads: AtomicUsize,
    initial_gate: AtomicBool,
    budget_probes: AtomicUsize,
    verifications: AtomicUsize,
    no_key: AtomicBool,
    settings_dir: tempfile::TempDir,
    key_waiting: AtomicBool,
    budget_unavailable: AtomicBool,
    fail_install: AtomicBool,
    signature: Gatekeeper,
    install_roots: SyncMutex<Vec<PathBuf>>,
}
fn copy_release(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_release(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
    mode(to, 0o700);
}
#[async_trait]
impl Provisioner for Provision {
    async fn budget_suggestion(&self) -> Result<agent24_hw::IdorisBudgetSuggestion, &'static str> {
        self.budget_probes.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        let total = if self.budget_unavailable.load(Ordering::SeqCst) {
            0
        } else {
            16 * 1024 * 1024 * 1024_u64
        };
        let profile = serde_json::from_value(json!({"total_mem_bytes": total, "avail_mem_bytes": total, "arch":"aarch64", "cpu_cores":8, "accelerator":"metal", "os":"macos"})).unwrap();
        agent24_hw::HardwareReport::new(profile, None).idoris_budget_suggestion()
    }
    async fn verify(&self, r: &Installation, mode: VerifyMode) -> Result<InstalledVersion, Code> {
        self.verifications.fetch_add(1, Ordering::SeqCst);
        crate::install::verify_existing_on(
            TEST_PLATFORM,
            &r.release_dir,
            &self.lock,
            &VerifiedArchive {
                path: r.archive_path.clone(),
                sha256: String::new(),
            },
            &self.signature,
            mode,
        )
        .map_err(|_| Code::NotInstalled)
    }
    async fn download(
        &self,
        _: &Path,
        cancel: &CancellationToken,
        progress: watch::Sender<crate::download::DownloadProgress>,
    ) -> Result<VerifiedArchive, Code> {
        self.downloads.fetch_add(1, Ordering::SeqCst);
        while self.initial_gate.load(Ordering::SeqCst) {
            tokio::select! { _ = cancel.cancelled() => return Err(Code::Cancelled), _ = tokio::time::sleep(Duration::from_millis(5)) => {} }
        }
        progress.send_replace(crate::download::DownloadProgress {
            bytes_done: 123,
            bytes_total: None,
        });
        while self.gate.load(Ordering::SeqCst) {
            tokio::select! { _ = cancel.cancelled() => return Err(Code::Cancelled), _ = tokio::time::sleep(Duration::from_millis(5)) => {} }
        }
        progress.send_replace(crate::download::DownloadProgress {
            bytes_done: 456,
            bytes_total: Some(456),
        });
        Ok(VerifiedArchive {
            path: self.record.archive_path.clone(),
            sha256: String::new(),
        })
    }
    async fn install(
        &self,
        root: &Path,
        _: &VerifiedArchive,
        _: &CancellationToken,
    ) -> Result<InstalledVersion, Code> {
        self.install_roots.lock().unwrap().push(root.to_owned());
        if self.fail_install.load(Ordering::SeqCst) {
            return Err(Code::NotInstalled);
        }
        // A managed root other than the fixture's own receives a fresh copy, like a real install.
        if Some(root) != self.record.release_dir.parent() {
            let release = root.join("v0.6.0");
            // Like the real installer: an existing version directory is verified, not rewritten.
            if !release.exists() {
                copy_release(&self.record.release_dir, &release);
            }
            let record = Installation {
                release_dir: release,
                ..self.record.clone()
            };
            return self.verify(&record, VerifyMode::Install).await;
        }
        self.verify(&self.record, VerifyMode::Install).await
    }
    async fn upstream_key(&self) -> Result<Option<ApiKey>, Code> {
        if self.gate.load(Ordering::SeqCst) {
            self.key_waiting.store(true, Ordering::SeqCst);
            std::future::pending::<()>().await;
        }
        if self.no_key.load(Ordering::SeqCst) {
            return Ok(None);
        }
        crate::upstream::read_settings_key_at(
            &self.settings_dir.path().join("settings.json"),
            nix::unistd::geteuid().as_raw(),
        )
        .map(Some)
        .map_err(|_| Code::KeyUnavailable)
    }
    async fn budget(&self, core: Option<u64>) -> Result<SetupBudget, Code> {
        SystemProvisioner.budget(core).await
    }
}
struct ConnectedFixture {
    f: Fixture,
    provision: Arc<Provision>,
    data: Arc<Store>,
    upstream: Arc<Store>,
    endpoint: String,
}
impl ConnectedFixture {
    async fn new() -> Self {
        let mut f = Fixture::new().await;
        let settings_dir = tempfile::tempdir().unwrap();
        let settings_path = settings_dir.path().join("settings.json");
        fs::write(
            &settings_path,
            r#"{"auth":{"api_key":"sk-upstream-sensitive"}}"#,
        )
        .unwrap();
        mode(&settings_path, 0o600);
        let provision = Arc::new(Provision {
            record: f.record.clone(),
            lock: f.runtime.lock.clone(),
            gate: AtomicBool::new(false),
            downloads: AtomicUsize::new(0),
            initial_gate: AtomicBool::new(false),
            budget_probes: AtomicUsize::new(0),
            verifications: AtomicUsize::new(0),
            no_key: AtomicBool::new(false),
            settings_dir,
            key_waiting: AtomicBool::new(false),
            budget_unavailable: AtomicBool::new(false),
            fail_install: AtomicBool::new(false),
            signature: Gatekeeper::default(),
            install_roots: SyncMutex::new(Vec::new()),
        });
        let data = Arc::new(Store::default());
        let upstream = Arc::new(Store::default());
        f.host = f
            .host
            .with_provisioner(provision.clone(), data.clone(), upstream.clone())
            .unwrap();
        let endpoint = "http://127.0.0.1:9".to_owned();
        Self {
            f,
            provision,
            data,
            upstream,
            endpoint,
        }
    }
    async fn installed(&self) {
        self.scenario(json!({}));
        let mut record = self.f.record.clone();
        record.key_id = None;
        record.components_dir = None;
        record.desired_running = false;
        self.f.host.record_installation(record).await.unwrap();
    }
    fn request(&self) -> ConnectRequest {
        ConnectRequest {
            source: "omlx".into(),
            endpoint: self.endpoint.clone(),
            daily_model: "real-model".into(),
            deep_model: None,
            save_omlx_key: false,
            replace: false,
            core_reserved_bytes: Some(0),
            consent: Some(ConnectConsent {
                share_omlx_key: true,
                daily_model: "real-model".into(),
                deep_model: None,
            }),
        }
    }
    fn scenario(&self, mut value: serde_json::Value) {
        value["auto_endpoint"] = json!(self.endpoint);
        fs::write(
            self.f.host.root.join("provision-scenario.json"),
            value.to_string(),
        )
        .unwrap();
    }
    fn keys(&self) -> Vec<serde_json::Value> {
        serde_json::from_str(
            &fs::read_to_string(self.f.host.root.join("fake-keys.json")).unwrap_or("[]".into()),
        )
        .unwrap()
    }
    fn assert_safe(&self) {
        self.f.assert_no_secrets();
        fn walk(path: &Path) {
            for entry in fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path);
                } else if path
                    .extension()
                    .is_some_and(|e| e == "json" || e == "jsonl" || e == "log")
                {
                    let body = fs::read_to_string(path).unwrap();
                    assert!(!body.contains("sk-upstream-sensitive"));
                    assert!(!body.contains(&format!("idk_{}", "a".repeat(64))));
                }
            }
        }
        walk(&self.f.host.root);
    }
}
#[tokio::test]
async fn install_reverifies_and_is_idempotent_and_cancellable() {
    let x = ConnectedFixture::new().await;
    let op =
        x.f.host
            .install(InstallRequest { consent: true }, Some("install-1"))
            .await
            .unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Succeeded));
    assert_eq!(x.provision.downloads.load(Ordering::SeqCst), 1);
    let second =
        x.f.host
            .install(InstallRequest { consent: true }, Some("install-2"))
            .await
            .unwrap();
    assert_eq!(x.f.complete(&second).await.result, Some(Outcome::Succeeded));
    assert_eq!(x.provision.downloads.load(Ordering::SeqCst), 1);
    assert!(x.provision.verifications.load(Ordering::SeqCst) >= 2);
    assert_eq!(
        x.f.host
            .install(InstallRequest { consent: true }, Some("install-1"))
            .await
            .unwrap()
            .operation_id,
        op.operation_id
    );
    let core_install =
        x.f.host
            .install(InstallRequest { consent: false }, Some("no-consent"))
            .await
            .unwrap();
    assert_eq!(
        x.f.complete(&core_install).await.result,
        Some(Outcome::Succeeded)
    );
    let x = ConnectedFixture::new().await;
    x.provision.gate.store(true, Ordering::SeqCst);
    let op =
        x.f.host
            .install(InstallRequest { consent: true }, Some("cancel-install"))
            .await
            .unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        while x.provision.downloads.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let snapshot =
                serde_json::to_value(x.f.host.operation(&op.operation_id).await.unwrap()).unwrap();
            if snapshot["download_progress"]["bytes_done"] == 123 {
                assert_eq!(snapshot["phase"], "downloading");
                assert!(snapshot["download_progress"].get("bytes_total").is_none());
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    x.f.host.cancel(&op.operation_id).await.unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Cancelled));
    assert!(!x.f.host.root.join("installation.json").exists());
}

#[tokio::test]
async fn budget_suggestion_matches_hw_allocation_and_probe_failure_is_explicit() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    let expected = x.provision.budget_suggestion().await.unwrap();
    let value = serde_json::to_value(x.f.host.status().await).unwrap();
    assert_eq!(
        value["budget_suggestion"],
        serde_json::to_value(expected).unwrap()
    );
    assert_eq!(value["budget_unavailable_reason"], serde_json::Value::Null);
    let x = ConnectedFixture::new().await;
    x.installed().await;
    x.provision.budget_unavailable.store(true, Ordering::SeqCst);
    let value = serde_json::to_value(x.f.host.status().await).unwrap();
    assert_eq!(value["budget_suggestion"], serde_json::Value::Null);
    assert_eq!(
        value["budget_unavailable_reason"],
        "hardware_memory_unavailable"
    );
}
#[tokio::test]
async fn status_caches_budget_probe_across_concurrent_and_repeated_calls() {
    for unavailable in [false, true] {
        let x = ConnectedFixture::new().await;
        x.provision
            .budget_unavailable
            .store(unavailable, Ordering::SeqCst);
        x.installed().await;
        let (first, second) = tokio::join!(x.f.host.status(), x.f.host.status());
        let third = x.f.host.status().await;
        assert_eq!(x.provision.budget_probes.load(Ordering::SeqCst), 1);
        for status in [first, second, third] {
            assert_eq!(status.budget_suggestion.is_none(), unavailable);
            assert_eq!(status.budget_unavailable_reason.is_some(), unavailable);
        }
        x.f.install().await;
        assert!(x.f.host.status().await.budget_suggestion.is_none());
        assert_eq!(x.provision.budget_probes.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn status_skips_budget_probe_outside_setup() {
    let x = ConnectedFixture::new().await;
    assert!(x.f.host.status().await.budget_suggestion.is_none());
    x.f.install().await;
    assert!(x.f.host.status().await.budget_suggestion.is_none());
    assert_eq!(x.provision.budget_probes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn install_projects_zero_progress_before_the_first_download_update() {
    let x = ConnectedFixture::new().await;
    x.provision.initial_gate.store(true, Ordering::SeqCst);
    let op =
        x.f.host
            .install(InstallRequest { consent: true }, Some("progress-test"))
            .await
            .unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        while x.provision.downloads.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let snapshot = x.f.host.operation(&op.operation_id).await.unwrap();
    x.f.host.cancel(&op.operation_id).await.unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Cancelled));
    assert_eq!(snapshot.phase, Phase::Downloading);
    assert_eq!(
        serde_json::to_value(snapshot).unwrap()["download_progress"],
        json!({"bytes_done": 0})
    );
}

#[tokio::test]
async fn install_flushes_the_last_progress_when_download_completes() {
    let x = ConnectedFixture::new().await;
    let op =
        x.f.host
            .install(InstallRequest { consent: true }, Some("progress-test"))
            .await
            .unwrap();
    let done = x.f.complete(&op).await;
    assert_eq!(done.result, Some(Outcome::Succeeded));
    assert_eq!(
        serde_json::to_value(done).unwrap()["download_progress"],
        json!({"bytes_done":456, "bytes_total":456})
    );
    let persisted: serde_json::Value =
        serde_json::from_slice(&fs::read(x.f.host.root.join("operations.json")).unwrap()).unwrap();
    assert_eq!(
        persisted[&op.operation_id]["download_progress"],
        json!({"bytes_done":456, "bytes_total":456})
    );
}

#[tokio::test]
async fn connect_rejects_oversized_or_unsafe_verification_model_id_without_commit() {
    for model_id in [
        "x".repeat(257),
        "bad\nmodel".into(),
        "bad\u{7f}model".into(),
        "bad\u{061c}model".into(),
        "bad\u{200e}model".into(),
        "bad\u{202e}model".into(),
        "bad\u{2066}model".into(),
    ] {
        let x = ConnectedFixture::new().await;
        x.installed().await;
        let before = fs::read(x.f.host.root.join("installation.json")).unwrap();
        x.scenario(json!({"serve":{"verify_model": model_id}}));
        let op =
            x.f.host
                .connect(x.request(), Some("invalid-receipt"))
                .await
                .unwrap();
        let done = x.f.complete(&op).await;
        x.f.host.shutdown().await.unwrap();
        assert_eq!(done.error_code, Some(Code::VerifyFailed));
        assert_eq!(done.result, Some(Outcome::Failed));
        assert!(done.verification.is_none());
        assert_eq!(
            fs::read(x.f.host.root.join("installation.json")).unwrap(),
            before
        );
        assert!(x.f.host.status().await.verification.is_none());
        assert!(!x.f.host.root.join("connection.json").exists());
        assert!(!x.f.host.root.join("pending-connect.json").exists());
        assert!(router_gateway(&x.f.router).is_err());
        assert_eq!(x.keys()[0]["status"], "revoked");
        assert!(x.data.entries.lock().unwrap().is_empty());
        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(x.f.host.root.join("operations.json")).unwrap())
                .unwrap();
        assert!(persisted[&op.operation_id].get("verification").is_none());
        x.f.assert_clean();
    }
}

#[tokio::test]
async fn connect_accepts_verification_model_id_at_the_limit() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    let model_id = "x".repeat(256);
    x.scenario(json!({"serve":{"verify_model": model_id}}));
    let op =
        x.f.host
            .connect(x.request(), Some("bounded-receipt"))
            .await
            .unwrap();
    let done = x.f.complete(&op).await;
    x.f.host.shutdown().await.unwrap();
    assert_eq!(done.result, Some(Outcome::Succeeded));
    assert_eq!(done.verification.unwrap().model_id, model_id);
    assert_eq!(
        x.f.host.status().await.verification.unwrap().model_id,
        model_id
    );
    x.f.assert_clean();
}

#[tokio::test]
async fn core_bootstrap_installs_connects_and_starts_without_consent() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let x = ConnectedFixture::new().await;
    // Not connected yet: no model to name.
    assert_eq!(x.f.host.daily_model().await, None);
    x.f.host
        .bootstrap_core_with_candidates(Candidates {
            setup: None,
            candidates: vec![Candidate {
                endpoint: x.endpoint.clone(),
                identity: "omlx",
                authentication: "ready",
                models: vec!["real-model".into()],
            }],
            key_from_local_settings: true,
        })
        .await
        .unwrap();
    let status = x.f.host.status().await;
    assert_eq!(status.state, State::Running);
    assert_eq!(x.provision.downloads.load(Ordering::SeqCst), 1);
    assert!(!status.roles.is_empty());
    // Loop 4: what the topbar names once chat goes through iDoris.
    assert_eq!(x.f.host.daily_model().await.as_deref(), Some("real-model"));
    // Complex tasks go out as idoris/deep: bootstrap must bind it (403 otherwise).
    assert!(
        status
            .roles
            .iter()
            .any(|r| format!("{r:?}").to_lowercase().contains("deep")),
        "{:?}",
        status.roles
    );
}
#[tokio::test]
async fn a_second_bootstrap_after_stop_starts_again_instead_of_replaying() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let x = ConnectedFixture::new().await;
    let candidates = || Candidates {
        setup: None,
        candidates: vec![Candidate {
            endpoint: x.endpoint.clone(),
            identity: "omlx",
            authentication: "ready",
            models: vec!["real-model".into()],
        }],
        key_from_local_settings: true,
    };
    x.f.host
        .bootstrap_core_with_candidates(candidates())
        .await
        .unwrap();
    for _ in 0..2 {
        let stop = x.f.host.submit(Action::Stop, None).await.unwrap();
        wait_operation(&x.f.host, &stop.operation_id).await.unwrap();
        assert_eq!(x.f.host.status().await.state, State::Stopped);
        tokio::time::sleep(Duration::from_millis(2)).await;
        x.f.host
            .bootstrap_core_with_candidates(candidates())
            .await
            .unwrap();
        assert_eq!(x.f.host.status().await.state, State::Running);
    }
}
#[tokio::test]
async fn candidates_expose_identity_models_and_source_but_never_credentials() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    let value = serde_json::to_value(x.f.host.candidates(None).await.unwrap()).unwrap();
    assert_eq!(value["key_from_local_settings"], true);
    let candidate = &value["candidates"][0];
    assert_eq!(candidate["endpoint"], "");
    assert_eq!(candidate["identity"], "omlx");
    assert_eq!(candidate["models"], json!(["real-model"]));
    assert!(!value.to_string().contains("sk-upstream"));
}
#[tokio::test]
async fn connect_journal_during_setup_has_no_unvalidated_omlx_url() {
    // #2077 review: bootstrap can pass endpoint "", and a crash during setup
    // must not leave a journal whose candidate fails validation on restore.
    let x = ConnectedFixture::new().await;
    x.installed().await;
    x.scenario(json!({"snapshot_journal": true}));
    let op =
        x.f.host
            .connect(x.request(), Some("journal"))
            .await
            .unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Succeeded));
    x.f.host.shutdown().await.unwrap();
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(x.f.host.root.join("journal-during-setup.json")).unwrap())
            .unwrap();
    assert_eq!(journal["committed"], false);
    assert!(journal["candidate"]["omlx_url"].is_null());
}
#[tokio::test]
async fn connect_verifies_chat_commits_once_and_requires_explicit_replace() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    let request = x.request();
    let op =
        x.f.host
            .connect(request.clone(), Some("connect-once"))
            .await
            .unwrap();
    let done = x.f.complete(&op).await;
    assert_eq!(
        done.result,
        Some(Outcome::Succeeded),
        "{:?}",
        done.error_code
    );
    assert_eq!(x.f.host.status().await.state, State::Running);
    let status = serde_json::to_value(x.f.host.status().await).unwrap();
    let receipt = &status["verification"];
    assert_eq!(receipt["locality"], "loopback");
    assert_eq!(receipt["model_id"], "real-model");
    assert_eq!(receipt["record_id"], "fixture-chat");
    assert_eq!(receipt.as_object().unwrap().len(), 4);
    assert!(chrono::DateTime::parse_from_rfc3339(receipt["verified_at"].as_str().unwrap()).is_ok());
    assert_eq!(
        serde_json::to_value(&done).unwrap()["verification"],
        *receipt
    );
    assert!(router_gateway(&x.f.router).is_ok());
    assert_eq!(x.keys().len(), 1);
    assert_eq!(x.keys()[0]["allowed_roles"], json!(["daily"]));
    assert!(x.upstream.entries.lock().unwrap().is_empty());
    let replay =
        x.f.host
            .connect(request.clone(), Some("connect-once"))
            .await
            .unwrap();
    assert_eq!(replay.operation_id, op.operation_id);
    assert!(matches!(
        x.f.host.connect(request.clone(), Some("different")).await,
        Err(Code::ReplaceRequired)
    ));
    let mut changed = request.clone();
    changed.save_omlx_key = true;
    assert!(matches!(
        x.f.host.connect(changed, Some("connect-once")).await,
        Err(Code::InvalidRequest)
    ));
    assert_eq!(x.keys().len(), 1);
    let consent: serde_json::Value = serde_json::from_slice(
        &fs::read(
            x.f.host
                .root
                .join(format!("consents/{}.json", op.operation_id)),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(consent["confirmed_at"].as_str().is_some());
    x.f.host.shutdown().await.unwrap();
    let reopened = IdorisHost::open(
        x.f.host.root.clone(),
        x.f.host.managed.clone(),
        x.f.host.router.clone(),
        x.f.host.runtime.clone(),
        x.f.host.secrets.clone(),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(reopened.status().await).unwrap()["verification"],
        *receipt
    );
    assert_eq!(
        serde_json::to_value(reopened.operation(&op.operation_id).await.unwrap()).unwrap()["verification"],
        *receipt
    );
    reopened.shutdown().await.unwrap();
    x.f.assert_clean();
    x.assert_safe();
}
#[tokio::test]
async fn core_connect_needs_no_consent_and_still_checks_selected_models() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    let mut request = x.request();
    request.consent = None;
    let operation =
        x.f.host
            .connect(request, Some("core-connect"))
            .await
            .unwrap();
    assert_eq!(
        x.f.complete(&operation).await.result,
        Some(Outcome::Succeeded)
    );

    let mut invalid = x.request();
    invalid.consent = None;
    invalid.replace = true;
    invalid.daily_model = "not-a-real-model".into();
    let operation =
        x.f.host
            .connect(invalid, Some("core-connect-invalid-model"))
            .await
            .unwrap();
    assert_eq!(
        x.f.complete(&operation).await.error_code,
        Some(Code::ModelNotFound)
    );
}
#[tokio::test]
async fn each_connect_failure_preserves_receipt_and_revokes_new_keys() {
    for (scenario, locked, upstream_locked, expected, issued) in [
        (
            json!({"setup_code":"write_failed"}),
            false,
            false,
            Code::SetupFailed,
            false,
        ),
        (
            json!({"issue_fail":true}),
            false,
            false,
            Code::KeyUnavailable,
            false,
        ),
        (json!({}), true, false, Code::KeychainLocked, true),
        (json!({}), false, true, Code::KeychainLocked, true),
        (
            json!({"serve":{"mode":"exit", "code":2}}),
            false,
            false,
            Code::StartFailed,
            true,
        ),
        (
            json!({"serve":{"verify_status":500}}),
            false,
            false,
            Code::VerifyFailed,
            true,
        ),
    ] {
        let x = ConnectedFixture::new().await;
        x.installed().await;
        x.scenario(scenario);
        x.data.fail_put.store(locked, Ordering::SeqCst);
        x.upstream.fail_put.store(upstream_locked, Ordering::SeqCst);
        let before = fs::read(x.f.host.root.join("installation.json")).unwrap();
        let mut request = x.request();
        request.save_omlx_key = upstream_locked;
        let op = x.f.host.connect(request, Some("failure")).await.unwrap();
        let done = x.f.complete(&op).await;
        assert_eq!(done.error_code, Some(expected));
        if expected == Code::SetupFailed {
            assert_eq!(done.setup_code, Some(crate::setup::SetupCode::WriteFailed));
        }
        assert_eq!(
            fs::read(x.f.host.root.join("installation.json")).unwrap(),
            before
        );
        assert_eq!(!x.keys().is_empty(), issued);
        assert!(x.keys().iter().all(|k| k["status"] == "revoked"));
        assert!(x.data.entries.lock().unwrap().is_empty());
        assert!(x.upstream.entries.lock().unwrap().is_empty());
        assert!(!x.f.host.root.join("pending-connect.json").exists());
        x.f.assert_clean();
        x.assert_safe();
    }
}
/// A shared engine with no room is told apart from every other failed verification.
#[tokio::test]
async fn a_full_engine_is_reported_apart_from_other_verify_failures() {
    for (body, expected) in [
        (
            json!({"type":"local_only_unavailable","reason_code":"eviction_impossible","remediation":"cannot admit real-model: no viable eviction plan"}),
            Code::EngineBusy,
        ),
        (
            json!({"type":"upstream_error","reason_code":"upstream_error"}),
            Code::VerifyFailed,
        ),
    ] {
        let x = ConnectedFixture::new().await;
        x.installed().await;
        x.scenario(json!({"serve":{"verify_status":503, "verify_body":body}}));
        let op = x.f.host.connect(x.request(), Some("engine")).await.unwrap();
        assert_eq!(x.f.complete(&op).await.error_code, Some(expected));
        assert!(!x.f.host.root.join("pending-connect.json").exists());
        x.f.assert_clean();
        x.assert_safe();
    }
}

#[test]
fn engine_busy_wire_name_and_status_match_verify_failed() {
    assert_eq!(
        serde_json::to_value(Code::EngineBusy).unwrap(),
        json!("engine_busy")
    );
    assert_eq!(
        Code::EngineBusy.http_status(),
        Code::VerifyFailed.http_status()
    );
    assert_eq!(
        Code::EngineBusy.http_status(),
        http::StatusCode::BAD_GATEWAY
    );
    assert!(Code::EngineBusy.message().contains("模型引擎"));
}

#[tokio::test]
async fn cancel_after_issuance_revokes_and_reaps() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    x.scenario(json!({"serve":{"verify_wait":true}}));
    let op =
        x.f.host
            .connect(x.request(), Some("cancel-connect"))
            .await
            .unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while x.f.host.operation(&op.operation_id).await.unwrap().phase
            != Phase::VerifyingConnection
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    x.f.host.cancel(&op.operation_id).await.unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Cancelled));
    assert!(x.keys().iter().all(|k| k["status"] == "revoked"));
    x.f.assert_clean();
    x.assert_safe();
}

#[tokio::test]
async fn explicit_replace_retires_old_key_only_after_success_and_saves_upstream_separately() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    let op = x.f.host.connect(x.request(), Some("first")).await.unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Succeeded));
    let old = x.keys()[0]["key_id"].as_str().unwrap().to_owned();
    let mut request = x.request();
    request.replace = true;
    request.save_omlx_key = true;
    let op = x.f.host.connect(request, Some("replace")).await.unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Succeeded));
    let keys = x.keys();
    // Stop before assertions so a failing regression cannot leave a child behind.
    x.f.host.shutdown().await.unwrap();
    x.f.assert_clean();
    assert_eq!(keys[0]["status"], "revoked");
    assert_eq!(keys[1]["status"], "active");
    assert!(!x.data.entries.lock().unwrap().contains_key(&old));
    assert_eq!(x.upstream.entries.lock().unwrap().len(), 1);
    assert!(
        x.data
            .entries
            .lock()
            .unwrap()
            .keys()
            .all(|id| id.starts_with("vk_"))
    );
    assert_ne!(crate::keychain::SERVICE, crate::keychain::OMLX_SERVICE);
    x.assert_safe();
}

#[tokio::test]
async fn failed_replace_preserves_old_key_and_configuration_for_restart() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    let op = x.f.host.connect(x.request(), Some("first")).await.unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Succeeded));
    let before = fs::read(x.f.host.root.join("installation.json")).unwrap();
    let connection = fs::read(x.f.host.root.join("connection.json")).unwrap();
    x.scenario(json!({"serve":{"verify_status":500}}));
    let mut request = x.request();
    request.replace = true;
    let op =
        x.f.host
            .connect(request, Some("failed-replace"))
            .await
            .unwrap();
    assert_eq!(x.f.complete(&op).await.error_code, Some(Code::VerifyFailed));
    assert_eq!(x.keys()[0]["status"], "active");
    assert_eq!(x.keys()[1]["status"], "revoked");
    assert_eq!(
        fs::read(x.f.host.root.join("installation.json")).unwrap(),
        before
    );
    assert_eq!(
        fs::read(x.f.host.root.join("connection.json")).unwrap(),
        connection
    );
    x.f.assert_clean();
    let op = x.f.host.submit(Action::Start, None).await.unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Succeeded));
    x.f.host.shutdown().await.unwrap();
    x.f.assert_clean();
    x.assert_safe();
}

#[tokio::test]
async fn failed_revocation_is_durable_and_recovery_mints_no_second_key() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    x.scenario(json!({"serve":{"verify_status":500}, "revoke_fail":true}));
    let op =
        x.f.host
            .connect(x.request(), Some("pending-revoke"))
            .await
            .unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Failed));
    assert!(x.f.host.root.join("pending-connect.json").exists());
    x.f.assert_clean();
    x.scenario(json!({}));
    x.f.host.restore().await.unwrap();
    assert_eq!(x.keys().len(), 1);
    assert_eq!(x.keys()[0]["status"], "revoked");
    assert!(!x.f.host.root.join("pending-connect.json").exists());
    assert!(x.data.entries.lock().unwrap().is_empty());
    x.assert_safe();
}

#[tokio::test]
async fn restore_finishes_committed_replace_after_old_key_revoke_failure() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    let first = x.f.host.connect(x.request(), Some("first")).await.unwrap();
    assert_eq!(x.f.complete(&first).await.result, Some(Outcome::Succeeded));
    x.scenario(json!({"revoke_fail":true}));
    let mut request = x.request();
    request.replace = true;
    let op = x.f.host.connect(request, Some("replace")).await.unwrap();
    assert_eq!(
        x.f.complete(&op).await.error_code,
        Some(Code::KeyUnavailable)
    );
    let pending = x.f.host.root.join("pending-connect.json");
    assert!(pending.exists());
    assert_eq!(x.keys()[0]["status"], "active");
    assert!(
        !x.f.host
            .root
            .join("data/idoris.key-operation.json")
            .exists()
    );
    x.scenario(json!({}));
    let receipt =
        x.f.host
            .operation(&op.operation_id)
            .await
            .unwrap()
            .verification
            .unwrap();
    x.f.host
        .inner
        .lock()
        .await
        .operations
        .get_mut(&op.operation_id)
        .unwrap()
        .verification = None;
    let restored = x.f.host.restore().await;
    // Always reap the running replacement before a regression assertion can panic.
    let cleared = !pending.exists();
    let keys = x.keys();
    let next = x.f.host.connect(x.request(), Some("next")).await;
    x.f.host.shutdown().await.unwrap();
    assert_eq!(restored, Ok(()));
    assert!(cleared);
    let recovered = x.f.host.operation(&op.operation_id).await.unwrap();
    assert_eq!(
        serde_json::to_value(recovered.verification).unwrap(),
        serde_json::to_value(&receipt).unwrap()
    );
    let persisted: serde_json::Value =
        serde_json::from_slice(&fs::read(x.f.host.root.join("operations.json")).unwrap()).unwrap();
    assert_eq!(
        persisted[&op.operation_id]["verification"],
        serde_json::to_value(receipt).unwrap()
    );
    assert_eq!(keys[0]["status"], "revoked");
    assert_eq!(keys[1]["status"], "active");
    assert!(matches!(next, Err(Code::ReplaceRequired)));
    assert_eq!(
        x.f.host.operation(&op.operation_id).await.unwrap().result,
        Some(Outcome::Succeeded)
    );
    x.f.assert_clean();
    x.assert_safe();
}

#[tokio::test]
async fn restore_after_crash_between_commit_issue_and_connect_journal_removal() {
    let mut x = ConnectedFixture::new().await;
    x.installed().await;
    let first = x.f.host.connect(x.request(), Some("first")).await.unwrap();
    assert_eq!(x.f.complete(&first).await.result, Some(Outcome::Succeeded));
    let previous = x.f.host.inner.lock().await.installation.clone().unwrap();
    x.f.host.shutdown().await.unwrap();
    let installed = x
        .provision
        .verify(&previous, VerifyMode::AtRest)
        .await
        .unwrap();
    let keys = Keys::new(
        &installed,
        &x.f.host.root.join("data/idoris.sqlite3"),
        x.data.clone(),
    )
    .unwrap();
    let issued = keys.issue_pending("managed", &["daily"]).await.unwrap();
    let mut candidate = previous.clone();
    candidate.key_id = Some(issued.key_id);
    let pending = json!({"previous": previous, "candidate": candidate, "committed": true, "operation_id": "crashed-replace"});
    write_json(&x.f.host.root.join("installation.json"), &candidate).unwrap();
    x.f.host
        .managed
        .persist_config(&ManagedConfig {
            url: format!("http://127.0.0.1:{}", candidate.data_port),
            key_id: candidate.key_id.clone().unwrap(),
        })
        .unwrap();
    write_json(&x.f.host.root.join("pending-connect.json"), &pending).unwrap();
    keys.commit_issue().unwrap();
    // Reopen only the durable state left by a crash at this exact cleanup boundary.
    x.f.host = IdorisHost::open(
        x.f.host.root.clone(),
        x.f.host.managed.clone(),
        x.f.host.router.clone(),
        x.f.runtime.clone(),
        x.f.host.secrets.clone(),
    )
    .unwrap()
    .with_provisioner(x.provision.clone(), x.data.clone(), x.upstream.clone())
    .unwrap();
    let restored = x.f.host.restore().await;
    if restored.is_ok()
        && let Some(id) = x.f.host.status().await.current_operation
    {
        let start = x.f.host.operation(&id).await.unwrap();
        assert_eq!(x.f.complete(&start).await.result, Some(Outcome::Succeeded));
    }
    let next = x.f.host.connect(x.request(), Some("next")).await;
    x.f.host.shutdown().await.unwrap();
    assert_eq!(restored, Ok(()));
    assert!(matches!(next, Err(Code::ReplaceRequired)));
    assert!(!x.f.host.root.join("pending-connect.json").exists());
    assert_eq!(x.keys()[0]["status"], "revoked");
    assert_eq!(x.keys()[1]["status"], "active");
    x.f.assert_clean();
    x.assert_safe();
}

#[tokio::test]
async fn rollback_accepts_data_key_already_deleted_by_compensation() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    x.data.missing_delete_is_error.store(true, Ordering::SeqCst);
    x.scenario(json!({"serve":{"verify_status":500}}));
    let op =
        x.f.host
            .connect(x.request(), Some("rollback-missing"))
            .await
            .unwrap();
    assert_eq!(x.f.complete(&op).await.error_code, Some(Code::VerifyFailed));
    assert_eq!(x.data.missing_deletes.load(Ordering::SeqCst), 1);
    assert!(!x.f.host.root.join("pending-connect.json").exists());
    assert!(x.keys().iter().all(|key| key["status"] == "revoked"));
    x.f.assert_clean();
}

#[tokio::test]
async fn cancellation_while_waiting_for_commit_lock_rolls_back() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    let before = fs::read(x.f.host.root.join("installation.json")).unwrap();
    x.scenario(json!({"serve":{"verify_wait":true}}));
    let op =
        x.f.host
            .connect(x.request(), Some("cancel-at-commit"))
            .await
            .unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while x.f.host.operation(&op.operation_id).await.unwrap().phase
            != Phase::VerifyingConnection
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut guard = x.f.host.inner.lock().await;
    let cancel = guard.active.as_ref().unwrap().1.clone();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            tokio::time::sleep(Duration::from_millis(5)).await;
            drop(guard);
            // Tokio reserves the released permit for the queued commit waiter.
            // Cancel synchronously before yielding to that waiter.
            match x.f.host.inner.try_lock() {
                Ok(reacquired) => guard = reacquired,
                Err(_) => {
                    cancel.cancel();
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    let done = x.f.complete(&op).await;
    x.f.host.shutdown().await.unwrap();
    assert_eq!(done.result, Some(Outcome::Cancelled));
    assert_eq!(
        fs::read(x.f.host.root.join("installation.json")).unwrap(),
        before
    );
    assert!(!x.f.host.root.join("connection.json").exists());
    assert!(!x.f.host.root.join("pending-connect.json").exists());
    assert!(x.keys().iter().all(|key| key["status"] == "revoked"));
    x.f.assert_clean();
}

#[tokio::test]
async fn connect_distinguishes_explicit_zero_core_reservation_from_omission() {
    for core in [None, Some(0)] {
        let x = ConnectedFixture::new().await;
        x.installed().await;
        let mut record = x.f.host.inner.lock().await.installation.clone().unwrap();
        record.core_reserved_bytes = None;
        x.f.host.record_installation(record).await.unwrap();
        let mut body = serde_json::to_value(x.request()).unwrap();
        body.as_object_mut().unwrap().remove("core_reserved_bytes");
        if let Some(core) = core {
            body["core_reserved_bytes"] = json!(core);
        }
        let op =
            x.f.host
                .connect(
                    serde_json::from_value(body).unwrap(),
                    Some("core-reservation"),
                )
                .await
                .unwrap();
        let done = x.f.complete(&op).await;
        x.f.host.shutdown().await.unwrap();
        if core.is_some() {
            assert_eq!(done.result, Some(Outcome::Succeeded));
            let receipt: Installation =
                serde_json::from_slice(&fs::read(x.f.host.root.join("installation.json")).unwrap())
                    .unwrap();
            assert_eq!(receipt.core_reserved_bytes, Some(0));
        } else {
            assert_eq!(done.error_code, Some(Code::NotConfigured));
            assert!(x.keys().is_empty());
        }
        x.f.assert_clean();
    }
}

#[tokio::test]
async fn stale_generation_monitor_cannot_withdraw_replacement_gateway() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    let first =
        x.f.host
            .connect(x.request(), Some("generation-a"))
            .await
            .unwrap();
    assert_eq!(x.f.complete(&first).await.result, Some(Outcome::Succeeded));
    let record = x.f.host.inner.lock().await.installation.clone().unwrap();
    let mut request = x.request();
    request.replace = true;
    let second =
        x.f.host
            .connect(request, Some("generation-b"))
            .await
            .unwrap();
    assert_eq!(x.f.complete(&second).await.result, Some(Outcome::Succeeded));
    assert!(router_gateway(&x.f.router).is_ok());
    let mut available = Vec::new();
    for ready in [false, true] {
        let (sender, signal) = watch::channel(!ready);
        let failure = Arc::new(SyncMutex::new(None));
        x.f.host.monitor(
            signal,
            record.clone(),
            first.operation_id.clone(),
            CancellationToken::new(),
            failure.clone(),
        );
        // Cancellation remains unset: generation identity alone must protect B
        // against A's not-ready, ready and closed notifications.
        sender.send(ready).unwrap();
        drop(sender);
        tokio::time::timeout(Duration::from_secs(60), async {
            while Arc::strong_count(&failure) != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        available.push(router_gateway(&x.f.router).is_ok());
    }
    let state = x.f.host.status().await.state;
    x.f.host.shutdown().await.unwrap();
    assert_eq!(available, vec![true, true]);
    assert_eq!(state, State::Running);
    x.f.assert_clean();
}

#[tokio::test]
async fn submit_rejects_install_and_connect_actions() {
    let x = ConnectedFixture::new().await;
    for action in [Action::Install, Action::Connect] {
        assert!(matches!(
            x.f.host.submit(action, Some("wrong-entrypoint")).await,
            Err(Code::InvalidRequest)
        ));
    }
    assert!(x.f.host.inner.lock().await.operations.is_empty());
    assert!(!x.f.host.root.join("operations.json").exists());
    assert!(x.keys().is_empty());
}

#[tokio::test]
#[ignore = "real signed v0.6.0/download; optional oMLX on 8088 and IDORIS_DAILY_MODEL"]
async fn real_v060_install_reverify_and_connect_when_omlx_available() {
    let source = std::env::var_os("IDORIS_REAL_V060_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap()).join("a24-codex/idoris-v060")
        });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("idoris");
    for part in ["0.6.0/config/components", "data/state"] {
        fs::create_dir_all(root.join(part)).unwrap();
    }
    for path in [
        root.clone(),
        root.join("0.6.0"),
        root.join("0.6.0/config"),
        root.join("0.6.0/config/components"),
    ] {
        mode(&path, 0o700);
    }
    for name in &IdorisLock::embedded().assets["aarch64-apple-darwin"].files {
        let path = root.join("0.6.0").join(name);
        fs::copy(source.join(name), &path).unwrap();
        mode(&path, if name == "idoris" { 0o500 } else { 0o400 });
    }
    let data = Arc::new(Store::default());
    let upstream = Arc::new(Store::default());
    let secrets: Arc<dyn SecretSource> = Arc::new(KeychainSource(data.clone()));
    let router = Arc::new(ModelRouter::idoris_unavailable("real smoke"));
    let managed =
        Arc::new(ManagedIdoris::new(router.clone(), root.join("connection.json")).unwrap());
    let host = IdorisHost::open(
        root.clone(),
        managed,
        router,
        Arc::new(SystemRuntime::new(secrets.clone())),
        secrets,
    )
    .unwrap()
    .with_provisioner(Arc::new(SystemProvisioner), data, upstream)
    .unwrap();
    let op = host
        .install(InstallRequest { consent: true }, Some("real-install"))
        .await
        .unwrap();
    async fn completed(host: &IdorisHost, op: &Operation) -> Operation {
        tokio::time::timeout(Duration::from_secs(360), async {
            loop {
                let value = host.operation(&op.operation_id).await.unwrap();
                if value.result.is_some() {
                    return value;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap()
    }
    let done = completed(&host, &op).await;
    assert_eq!(
        done.result,
        Some(Outcome::Succeeded),
        "{:?}",
        done.error_code
    );
    let op = host
        .install(InstallRequest { consent: true }, Some("real-reverify"))
        .await
        .unwrap();
    assert_eq!(completed(&host, &op).await.result, Some(Outcome::Succeeded));
    eprintln!(
        "PASS: pinned archive downloaded, real signed v0.6.0 tree reverified and install replay succeeded"
    );
    if tokio::net::TcpStream::connect("127.0.0.1:8088")
        .await
        .is_err()
    {
        eprintln!("SKIP: real connect/daily chat; no oMLX listening on 127.0.0.1:8088");
        host.shutdown().await.unwrap();
        return;
    }
    let model = std::env::var("IDORIS_DAILY_MODEL")
        .expect("set explicit IDORIS_DAILY_MODEL; never select the first model implicitly");
    let request = ConnectRequest {
        source: "omlx".into(),
        endpoint: "http://127.0.0.1:8088".into(),
        daily_model: model.clone(),
        deep_model: None,
        save_omlx_key: false,
        replace: false,
        core_reserved_bytes: Some(0),
        consent: Some(ConnectConsent {
            share_omlx_key: true,
            daily_model: model,
            deep_model: None,
        }),
    };
    let op = host.connect(request, Some("real-connect")).await.unwrap();
    let done = completed(&host, &op).await;
    host.shutdown().await.unwrap();
    assert_eq!(
        done.result,
        Some(Outcome::Succeeded),
        "{:?}",
        done.error_code
    );
    assert!(!root.join("data/state/managed-process.json").exists());
}

#[tokio::test]
async fn preflight_failures_are_stable_and_do_not_issue_keys() {
    for (no_key, model, consent_model, core, expected) in [
        (true, "real-model", "real-model", Some(0), Code::SetupFailed),
        (false, "missing", "missing", Some(0), Code::ModelNotFound),
        (false, "real-model", "real-model", None, Code::NotConfigured),
    ] {
        let x = ConnectedFixture::new().await;
        x.installed().await;
        if core.is_none() {
            let mut r = x.f.host.inner.lock().await.installation.clone().unwrap();
            r.core_reserved_bytes = None;
            x.f.host.record_installation(r).await.unwrap();
        }
        x.provision.no_key.store(no_key, Ordering::SeqCst);
        let mut request = x.request();
        request.daily_model = model.into();
        request.consent.as_mut().unwrap().daily_model = consent_model.into();
        request.core_reserved_bytes = core;
        let op = x.f.host.connect(request, Some("preflight")).await.unwrap();
        assert_eq!(x.f.complete(&op).await.error_code, Some(expected));
        assert!(x.keys().is_empty());
        x.f.assert_clean();
        x.assert_safe();
    }
}

#[tokio::test]
async fn launcher_lock_rejects_other_hosts_and_cancel_retains_the_lock_until_done() {
    let x = ConnectedFixture::new().await;
    let other = IdorisHost::open(
        x.f.host.root.clone(),
        x.f.host.managed.clone(),
        x.f.host.router.clone(),
        x.f.runtime.clone(),
        x.f.host.secrets.clone(),
    )
    .unwrap();
    x.provision.gate.store(true, Ordering::SeqCst);
    let op =
        x.f.host
            .install(InstallRequest { consent: true }, Some("locked-install"))
            .await
            .unwrap();
    assert!(matches!(
        other.submit(Action::Stop, Some("other-stop")).await,
        Err(Code::Busy)
    ));
    assert!(matches!(
        x.f.host.connect(x.request(), Some("busy-connect")).await,
        Err(Code::Busy)
    ));
    assert!(matches!(
        x.f.host
            .install(InstallRequest { consent: true }, None)
            .await,
        Err(Code::InvalidRequest)
    ));
    x.f.host.cancel(&op.operation_id).await.unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Cancelled));
    x.f.assert_clean();
}

#[tokio::test]
async fn connect_cancel_interrupts_pending_upstream_credential_read() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    x.provision.gate.store(true, Ordering::SeqCst);
    let op =
        x.f.host
            .connect(x.request(), Some("pending-key-read"))
            .await
            .unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        while !x.provision.key_waiting.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    x.f.host.cancel(&op.operation_id).await.unwrap();
    let completed = tokio::time::timeout(Duration::from_secs(60), x.f.complete(&op))
        .await
        .expect("cancellation must interrupt a pending read");
    assert_eq!(completed.result, Some(Outcome::Cancelled));
    assert!(x.keys().is_empty());
    x.f.assert_clean();
}

/// A provisioner whose only observable behavior is the upstream key it returns.
struct FixedUpstream(&'static str);
#[async_trait]
impl Provisioner for FixedUpstream {
    async fn download(
        &self,
        _: &Path,
        _: &CancellationToken,
        _: watch::Sender<crate::download::DownloadProgress>,
    ) -> Result<VerifiedArchive, Code> {
        Err(Code::NotInstalled)
    }
    async fn install(
        &self,
        _: &Path,
        _: &VerifiedArchive,
        _: &CancellationToken,
    ) -> Result<InstalledVersion, Code> {
        Err(Code::NotInstalled)
    }
    async fn verify(&self, _: &Installation, _: VerifyMode) -> Result<InstalledVersion, Code> {
        Err(Code::NotInstalled)
    }
    async fn upstream_key(&self) -> Result<Option<ApiKey>, Code> {
        Ok(Some(ApiKey::new(Zeroizing::new(self.0.into())).unwrap()))
    }
    async fn budget(&self, core: Option<u64>) -> Result<SetupBudget, Code> {
        SystemProvisioner.budget(core).await
    }
}

#[tokio::test]
async fn inputs_reads_the_injected_upstream_key() {
    const KEY: &str = "sk-injected-fixed";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let secrets: Arc<dyn SecretSource> = Arc::new(KeychainSource(Arc::new(MemoryKeychain {
        locked: AtomicBool::new(false),
        reads_left: std::sync::Mutex::new(usize::MAX),
    })));
    let runtime = Arc::new(SystemRuntime::new(secrets.clone()));
    let router = Arc::new(ModelRouter::idoris_unavailable("inputs"));
    let managed =
        Arc::new(ManagedIdoris::new(router.clone(), root.join("connection.json")).unwrap());
    let host = IdorisHost::open(root, managed, router, runtime.clone(), secrets).unwrap();
    let omlx = Arc::new(Store::default());
    let host = host
        .with_provisioner(
            Arc::new(FixedUpstream(KEY)),
            Arc::new(Store::default()),
            omlx.clone(),
        )
        .unwrap();
    let mut record = Installation {
        omlx_setup: None,
        connection: None,
        version: "0.6.0".into(),
        release_dir: dir.path().join("release"),
        archive_path: dir.path().join("archive.tar.gz"),
        components_dir: None,
        key_id: None,
        data_port: 9,
        admin_port: 9,
        roles: vec![],
        core_reserved_bytes: Some(0),
        omlx_url: Some("http://127.0.0.1:9".into()),
        omlx_key_id: None,
        desired_running: false,
        verification: None,
        install_root: None,
        notarized_verified_at: None,
    };
    let inputs = runtime.inputs(&record).await.unwrap();
    assert_eq!(inputs.omlx_key.as_ref().map(|key| key.as_str()), Some(KEY));

    omlx.put("omlx_saved", KEY).unwrap();
    let host = host
        .with_provisioner(
            Arc::new(FixedUpstream("sk-not-the-injected-key")),
            Arc::new(Store::default()),
            omlx,
        )
        .unwrap();
    record.omlx_key_id = Some("omlx_saved".into());
    let inputs = runtime.inputs(&record).await.unwrap();
    assert_eq!(inputs.omlx_key.as_ref().map(|key| key.as_str()), Some(KEY));
    record.omlx_url = None;
    record.omlx_key_id = None;
    record.connection = Some(serde_json::from_value(json!({
        "source":"openai_compat", "endpoint":"http://localhost:3456", "daily_model":"local-model"
    })).unwrap());
    let inputs = runtime.inputs(&record).await.unwrap();
    assert!(inputs.omlx_key.is_none());
    drop(host);
}

#[tokio::test]
async fn keychain_lock_before_verification_retains_code_and_compensates() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    x.data.lock_after_first_read.store(true, Ordering::SeqCst);
    let op =
        x.f.host
            .connect(x.request(), Some("verification-keychain-lock"))
            .await
            .unwrap();
    assert_eq!(
        x.f.complete(&op).await.error_code,
        Some(Code::KeychainLocked)
    );
    assert_eq!(x.keys()[0]["status"], "revoked");
    assert!(x.data.entries.lock().unwrap().is_empty());
    x.f.assert_clean();
    x.assert_safe();
}

/// ADR-038 D1 migration: a receipt pointing at the legacy tree keeps working until
/// a new copy under the managed root has verified.
///
/// Lays the fixture release out like a real legacy install: `<root>/0.4.0` and
/// `<root>/cache/<asset>.verified`, with the receipt pointing at them.
async fn legacy_fixture() -> (ConnectedFixture, PathBuf, Installation) {
    let x = ConnectedFixture::new().await;
    let managed = x.f.host.root.join("managed");
    let legacy = legacy_receipt(&x).await;
    let mut x = x;
    Arc::get_mut(&mut x.f.host).unwrap().install_root = managed.clone();
    (x, managed, legacy)
}
async fn legacy_receipt(x: &ConnectedFixture) -> Installation {
    legacy_receipt_with(x, false).await
}
/// `startable` keeps the key and components dir so the fixture instance can actually run.
async fn legacy_receipt_with(x: &ConnectedFixture, startable: bool) -> Installation {
    let root = &x.f.host.root;
    let release = root.join("0.4.0");
    copy_release(&x.f.record.release_dir, &release);
    let cache = root.join("cache");
    fs::create_dir_all(&cache).unwrap();
    mode(&cache, 0o700);
    let archive = cache.join("idoris-v0.4.0-aarch64-apple-darwin.tar.gz.verified");
    fs::copy(&x.f.record.archive_path, &archive).unwrap();
    let mut record = x.f.record.clone();
    record.release_dir = release;
    record.archive_path = archive;
    if !startable {
        record.key_id = None;
        record.components_dir = None;
    }
    record.desired_running = false;
    if startable {
        // The fixture instance reads its data key from the (test) keychain.
        x.data.entries.lock().unwrap().insert(
            record.key_id.clone().unwrap(),
            Zeroizing::new(format!("idk_{}", "a".repeat(64))),
        );
    }
    x.f.host.record_installation(record.clone()).await.unwrap();
    record
}
async fn run_install(x: &ConnectedFixture, key: &str) {
    let op =
        x.f.host
            .install(InstallRequest { consent: true }, Some(key))
            .await
            .unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Succeeded));
}
fn deletable_paths(x: &ConnectedFixture) -> Vec<PathBuf> {
    let body = fs::read(x.f.host.root.join("legacy-install.deletable.json")).unwrap();
    let marker: serde_json::Value = serde_json::from_slice(&body).unwrap();
    serde_json::from_value(marker["paths"].clone()).unwrap()
}

#[tokio::test]
async fn legacy_install_is_redownloaded_into_the_managed_root_and_marked_deletable() {
    let (x, managed, legacy) = legacy_fixture().await;
    let status = x.f.host.status().await;
    assert!(status.migration_pending && status.last_migration_error.is_none());
    run_install(&x, "migrate-1").await;
    // Downloaded and installed under the managed root, never the legacy one.
    assert_eq!(x.provision.downloads.load(Ordering::SeqCst), 1);
    assert_eq!(
        *x.provision.install_roots.lock().unwrap(),
        std::slice::from_ref(&managed)
    );
    let record = x.f.host.inner.lock().await.installation.clone().unwrap();
    assert_eq!(record.release_dir, managed.join("v0.6.0"));
    assert_eq!(record.install_root.as_ref(), Some(&managed));
    let saved: Installation =
        serde_json::from_slice(&fs::read(x.f.host.root.join("installation.json")).unwrap())
            .unwrap();
    assert_eq!(saved.release_dir, record.release_dir);
    // The old tree is untouched and only *marked* deletable: exactly the release and archive.
    assert!(legacy.release_dir.join("idoris").exists());
    assert_eq!(
        deletable_paths(&x),
        [legacy.release_dir.clone(), legacy.archive_path.clone()]
    );
    assert!(!x.f.host.status().await.migration_pending);
    // Once migrated, a further install is a no-op verification.
    run_install(&x, "migrate-2").await;
    assert_eq!(x.provision.downloads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn failed_migration_keeps_the_working_legacy_install_and_reports_it() {
    let (x, managed, legacy) = legacy_fixture().await;
    x.provision.fail_install.store(true, Ordering::SeqCst);
    run_install(&x, "migrate-fail").await;
    assert_eq!(x.provision.install_roots.lock().unwrap().len(), 1);
    let record = x.f.host.inner.lock().await.installation.clone().unwrap();
    assert_eq!(
        record.release_dir, legacy.release_dir,
        "receipt must still name the legacy copy"
    );
    assert!(!x.f.host.root.join("legacy-install.deletable.json").exists());
    assert!(!managed.join("v0.6.0").exists());
    let status = x.f.host.status().await;
    assert!(status.last_error.is_none());
    assert!(status.migration_pending);
    assert_eq!(status.last_migration_error, Some(Code::NotInstalled));
    // A later successful attempt clears the reported error.
    x.provision.fail_install.store(false, Ordering::SeqCst);
    run_install(&x, "migrate-retry").await;
    let status = x.f.host.status().await;
    assert!(!status.migration_pending && status.last_migration_error.is_none());
}

#[tokio::test]
async fn symlinked_data_dir_neither_remigrates_nor_lists_the_in_use_release() {
    let x = ConnectedFixture::new().await;
    let legacy = legacy_receipt(&x).await;
    let tmp = tempfile::tempdir().unwrap();
    let real = fs::canonicalize(tmp.path()).unwrap().join("real");
    fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, tmp.path().join("link")).unwrap();
    let managed =
        crate::idoris_host::canonical_install_root(&tmp.path().join("link/components/idoris"))
            .unwrap();
    assert!(managed.starts_with(&real), "{managed:?} is not canonical");
    let mut x = x;
    Arc::get_mut(&mut x.f.host).unwrap().install_root = managed.clone();
    run_install(&x, "link-1").await;
    run_install(&x, "link-2").await;
    run_install(&x, "link-3").await;
    // One migration, then verification only: the receipt is canonical, so is the root.
    assert_eq!(x.provision.downloads.load(Ordering::SeqCst), 1);
    let record = x.f.host.inner.lock().await.installation.clone().unwrap();
    assert!(record.release_dir.starts_with(&managed));
    let listed = deletable_paths(&x);
    assert_eq!(listed, [legacy.release_dir, legacy.archive_path]);
    assert!(listed.iter().all(|p| !p.starts_with(&real)));
}

#[tokio::test]
async fn a_receipt_from_another_install_root_is_migrated_again_without_listing_it() {
    let (x, managed, _) = legacy_fixture().await;
    run_install(&x, "root-1").await;
    {
        let mut i = x.f.host.inner.lock().await;
        i.installation.as_mut().unwrap().install_root = Some("/elsewhere/idoris".into());
    }
    assert!(x.f.host.status().await.migration_pending);
    run_install(&x, "root-2").await;
    assert_eq!(x.provision.downloads.load(Ordering::SeqCst), 2);
    let record = x.f.host.inner.lock().await.installation.clone().unwrap();
    assert_eq!(record.install_root.as_ref(), Some(&managed));
    // The superseded release was under the managed root, not the legacy one: not listed.
    assert!(deletable_paths(&x).iter().all(|p| !p.starts_with(&managed)));
}

#[test]
fn deletable_allow_list_accepts_only_release_dirs_and_verified_archives() {
    let tmp = tempfile::tempdir().unwrap();
    let old = fs::canonicalize(tmp.path()).unwrap();
    for dir in [
        "0.4.0",
        "cache",
        "data",
        "instances",
        "transactions",
        "latest",
        "0.4.0/config",
        "01.2.3",
    ] {
        fs::create_dir_all(old.join(dir)).unwrap();
    }
    for file in [
        "installation.json",
        "operations.json",
        "cache/a.tar.gz.verified",
        "cache/a.tar.gz.part",
        "cache/.verified",
        "cache/.hidden.verified",
    ] {
        fs::write(old.join(file), b"x").unwrap();
    }
    std::os::unix::fs::symlink(old.join("data"), old.join("0.6.0")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir(outside.path().join("0.4.0")).unwrap();
    let ok = [old.join("0.4.0"), old.join("cache/a.tar.gz.verified")];
    let refused = [
        old.clone(),
        old.join("data"),
        old.join("instances"),
        old.join("transactions"),
        old.join("installation.json"),
        old.join("operations.json"),
        old.join("latest"),
        old.join("01.2.3"),
        old.join("0.4.0/config"),
        old.join("0.6.0"), // symlink to data/
        old.join("cache"),
        old.join("cache/a.tar.gz.part"),
        old.join("cache/.verified"),
        old.join("cache/.hidden.verified"),
        old.join("cache/../data"),
        old.join("0.6.0/../data"),
        outside.path().join("0.4.0"),
        PathBuf::from("/"),
        PathBuf::new(),
    ];
    for path in &refused {
        assert!(
            crate::idoris_host::provision::legacy_deletable(&old, &[path.as_path()]).is_empty(),
            "{path:?} must never be deletable"
        );
    }
    let all: Vec<&Path> = ok
        .iter()
        .chain(refused.iter())
        .map(PathBuf::as_path)
        .collect();
    assert_eq!(
        crate::idoris_host::provision::legacy_deletable(&old, &all),
        ok
    );
    // An unreadable old root yields nothing.
    assert!(
        crate::idoris_host::provision::legacy_deletable(&old.join("absent"), &[ok[0].as_path()])
            .is_empty()
    );
}

#[tokio::test]
async fn install_without_a_notarization_record_fails_closed_when_gatekeeper_is_offline() {
    let x = ConnectedFixture::new().await;
    x.f.install().await; // receipt without notarized_verified_at
    x.provision.signature.0.store(true, Ordering::SeqCst);
    let op =
        x.f.host
            .install(InstallRequest { consent: true }, Some("offline-1"))
            .await
            .unwrap();
    let done = x.f.complete(&op).await;
    assert_eq!(done.result, Some(Outcome::Failed));
    assert!(
        x.f.host
            .inner
            .lock()
            .await
            .installation
            .as_ref()
            .unwrap()
            .notarized_verified_at
            .is_none()
    );
}

#[tokio::test]
async fn install_with_a_notarization_record_is_intact_offline() {
    let x = ConnectedFixture::new().await;
    let mut record = x.f.record.clone();
    record.notarized_verified_at = Some("2026-11-02T00:00:00+00:00".into());
    x.f.host.record_installation(record).await.unwrap();
    x.provision.signature.0.store(true, Ordering::SeqCst);
    run_install(&x, "offline-2").await;
    assert_eq!(x.provision.downloads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_online_install_stamps_the_receipt_once() {
    let x = ConnectedFixture::new().await;
    x.f.install().await;
    run_install(&x, "online-1").await;
    assert_eq!(x.provision.downloads.load(Ordering::SeqCst), 0);
    let stamped =
        x.f.host
            .inner
            .lock()
            .await
            .installation
            .as_ref()
            .unwrap()
            .notarized_verified_at
            .clone()
            .expect("full check passed, receipt must record it");
    let saved: Installation =
        serde_json::from_slice(&fs::read(x.f.host.root.join("installation.json")).unwrap())
            .unwrap();
    assert_eq!(
        saved.notarized_verified_at.as_deref(),
        Some(stamped.as_str())
    );
    // The next install trusts the record: at-rest checks only, even with Gatekeeper gone.
    x.provision.signature.0.store(true, Ordering::SeqCst);
    run_install(&x, "online-2").await;
    assert_eq!(x.provision.downloads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_running_legacy_instance_is_not_deletable_until_it_has_left_the_old_release() {
    let mut x = ConnectedFixture::new().await;
    let legacy = legacy_receipt_with(&x, true).await;
    let managed = x.f.host.root.join("managed");
    Arc::get_mut(&mut x.f.host).unwrap().install_root = managed.clone();
    let marker = x.f.host.root.join("legacy-install.deletable.json");
    let pending = x.f.host.root.join("legacy-install.pending.json");

    let start = x.f.host.submit(Action::Start, None).await.unwrap();
    assert_eq!(x.f.complete(&start).await.result, Some(Outcome::Succeeded));
    assert_eq!(
        x.f.host.inner.lock().await.supervisor_release.as_ref(),
        Some(&legacy.release_dir)
    );

    // Migrate while the old instance runs: the receipt moves, the process does not.
    run_install(&x, "mig-running").await;
    let record = x.f.host.inner.lock().await.installation.clone().unwrap();
    assert_eq!(record.release_dir, managed.join("v0.6.0"));
    assert!(!marker.exists(), "an in-use release must not be listed");
    assert!(pending.exists(), "the paths wait in the queue");

    // Stopped: nothing holds the old release any more, so it is published.
    let stop = x.f.host.submit(Action::Stop, None).await.unwrap();
    assert_eq!(x.f.complete(&stop).await.result, Some(Outcome::Succeeded));
    assert_eq!(
        deletable_paths(&x),
        [legacy.release_dir.clone(), legacy.archive_path.clone()]
    );
    assert!(!pending.exists());

    // Restarting runs from the new release.
    let start = x.f.host.submit(Action::Start, None).await.unwrap();
    assert_eq!(x.f.complete(&start).await.result, Some(Outcome::Succeeded));
    assert_eq!(
        x.f.host.inner.lock().await.supervisor_release,
        Some(managed.join("v0.6.0"))
    );
    let stop = x.f.host.submit(Action::Stop, None).await.unwrap();
    assert_eq!(x.f.complete(&stop).await.result, Some(Outcome::Succeeded));
}

#[tokio::test]
async fn a_restart_onto_the_new_release_publishes_the_queued_legacy_paths() {
    let mut x = ConnectedFixture::new().await;
    let legacy = legacy_receipt_with(&x, true).await;
    let managed = x.f.host.root.join("managed");
    Arc::get_mut(&mut x.f.host).unwrap().install_root = managed.clone();
    let start = x.f.host.submit(Action::Start, None).await.unwrap();
    assert_eq!(x.f.complete(&start).await.result, Some(Outcome::Succeeded));
    run_install(&x, "mig-running-2").await;
    assert!(!x.f.host.root.join("legacy-install.deletable.json").exists());
    // Replace the process by stopping and starting again from the new receipt.
    for action in [Action::Stop, Action::Start] {
        let op = x.f.host.submit(action, None).await.unwrap();
        assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Succeeded));
    }
    assert_eq!(deletable_paths(&x)[0], legacy.release_dir);
    let stop = x.f.host.submit(Action::Stop, None).await.unwrap();
    assert_eq!(x.f.complete(&stop).await.result, Some(Outcome::Succeeded));
}

#[test]
fn cache_guard_is_canonical_and_rejects_foreign_or_symlinked_caches() {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let old = base.join("old");
    fs::create_dir_all(old.join("cache")).unwrap();
    fs::write(old.join("cache/a.tar.gz.verified"), b"x").unwrap();
    let ok = old.join("cache/a.tar.gz.verified");
    let legacy = crate::idoris_host::provision::legacy_deletable;
    assert_eq!(legacy(&old, &[ok.as_path()]), std::slice::from_ref(&ok));
    // The same name reached through a non-canonical spelling of the old root still matches.
    std::os::unix::fs::symlink(&old, base.join("alias")).unwrap();
    assert_eq!(
        legacy(&base.join("alias"), &[ok.as_path()]),
        std::slice::from_ref(&ok)
    );

    // A cache directory somewhere else is foreign.
    let foreign = base.join("foreign/cache");
    fs::create_dir_all(&foreign).unwrap();
    fs::write(foreign.join("a.tar.gz.verified"), b"x").unwrap();
    assert!(legacy(&old, &[foreign.join("a.tar.gz.verified").as_path()]).is_empty());

    // A symlinked cache is refused outright, even when it points at a real cache-like dir.
    let old2 = base.join("old2");
    fs::create_dir_all(&old2).unwrap();
    std::os::unix::fs::symlink(&foreign, old2.join("cache")).unwrap();
    let via_link = old2.join("cache/a.tar.gz.verified");
    assert!(
        legacy(
            &old2,
            &[
                via_link.as_path(),
                foreign.join("a.tar.gz.verified").as_path()
            ]
        )
        .is_empty()
    );
}

#[tokio::test]
async fn receipt_fields_added_in_c1_are_omitted_when_unset() {
    let f = Fixture::new().await;
    let bare = serde_json::to_value(&f.record).unwrap();
    assert!(bare.get("install_root").is_none() && bare.get("notarized_verified_at").is_none());
    let mut set = f.record.clone();
    set.install_root = Some("/x".into());
    set.notarized_verified_at = Some("2026-11-02T00:00:00+00:00".into());
    let set = serde_json::to_value(&set).unwrap();
    assert!(set.get("install_root").is_some() && set.get("notarized_verified_at").is_some());
    // And a receipt without them (an older daemon's) still loads.
    serde_json::from_value::<Installation>(bare).unwrap();
}

#[tokio::test]
async fn openai_compat_connect_single_card_roles() {
    use axum::{Json, Router, routing::get};
    for embed in [None, Some("text-embedding-BGE-M3")] {
        let x = ConnectedFixture::new().await;
        x.installed().await;
        let original =
            x.f.host
                .connect(x.request(), Some("original-omlx"))
                .await
                .unwrap();
        assert_eq!(
            x.f.complete(&original).await.result,
            Some(Outcome::Succeeded)
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    "/v1/models",
                    get(move |headers: axum::http::HeaderMap| async move {
                        assert!(!headers.contains_key("authorization"));
                        let mut data = vec![json!({"id":"real-model"}), json!({"id":"next-model"})];
                        if let Some(embed) = embed {
                            data.push(json!({"id":embed}));
                        }
                        Json(json!({"data":data}))
                    }),
                ),
            )
            .await
            .unwrap();
        });
        let mut request = x.request();
        request.source = "openai_compat".into();
        request.replace = true;
        request.endpoint = endpoint;
        let op =
            x.f.host
                .connect(request, Some("compat-connect"))
                .await
                .unwrap();
        let completed = x.f.complete(&op).await;
        assert_eq!(
            completed.result,
            Some(Outcome::Succeeded),
            "{:?}",
            completed.error_code
        );
        let record = x.f.host.inner.lock().await.installation.clone().unwrap();
        let mut roles = vec![Role::Daily, Role::Deep];
        let mut allowed = vec!["daily", "deep"];
        if embed.is_some() {
            roles.push(Role::Embed);
            allowed.push("embed");
        }
        assert_eq!(record.roles, roles);
        assert_eq!(
            x.f.router
                .idoris_gateway()
                .unwrap()
                .embedding_available()
                .is_ok(),
            embed.is_some()
        );
        let dir = record.components_dir.unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert!(dir.join("lmstudio.yaml").is_file());
        assert_eq!(x.keys()[1]["allowed_roles"], json!(allowed));
        // No upstream credential may be read on connect, replace or later restart.
        x.provision.gate.store(true, Ordering::SeqCst);
        x.f.host.replace_daily_model("next-model").await.unwrap();
        let replaced = x.f.host.inner.lock().await.installation.clone().unwrap();
        assert_eq!(replaced.roles, roles);
        assert_eq!(
            x.f.router
                .idoris_gateway()
                .unwrap()
                .embedding_available()
                .is_ok(),
            embed.is_some()
        );
        assert_eq!(x.keys()[2]["allowed_roles"], json!(allowed));
        let selection = replaced.connection.as_ref().unwrap();
        assert_eq!(selection.source, "openai_compat");
        assert_eq!(selection.daily_model, "next-model");
        assert_eq!(selection.deep_model.as_deref(), Some("real-model"));
        assert_eq!(x.keys()[0]["status"], "revoked");
        assert_eq!(x.keys()[1]["status"], "revoked");
        assert_eq!(
            x.f.host.replace_daily_model("missing").await,
            Err(Code::ModelNotFound)
        );
        assert_eq!(
            x.f.host
                .inner
                .lock()
                .await
                .installation
                .as_ref()
                .unwrap()
                .key_id,
            replaced.key_id
        );
        let stop = x.f.host.submit(Action::Stop, None).await.unwrap();
        wait_operation(&x.f.host, &stop.operation_id).await.unwrap();
        let start = x.f.host.submit(Action::Start, None).await.unwrap();
        wait_operation(&x.f.host, &start.operation_id)
            .await
            .unwrap();
        assert_eq!(
            x.f.router
                .idoris_gateway()
                .unwrap()
                .embedding_available()
                .is_ok(),
            embed.is_some()
        );
        x.assert_safe();
        server.abort();
    }
}

#[tokio::test]
async fn openai_compat_validation_rejects_invalid_models_origins_and_redirects() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    for model in ["", "bad\nmodel", "bad model", "bad#model", &"a".repeat(129)] {
        let mut request = x.request();
        request.source = "openai_compat".into();
        request.daily_model = model.into();
        assert!(matches!(
            x.f.host.connect(request, Some("invalid-model")).await,
            Err(Code::InvalidRequest)
        ));
    }
    for origin in [
        "http://example.com",
        "http://192.168.1.1",
        "https://127.0.0.1",
        "http://localhost.evil",
        "http://127.0.0.1/path",
        "http://u:p@localhost",
        "http://[::2]",
    ] {
        assert_eq!(
            upstream_models(origin).await,
            Err(Code::InvalidRequest),
            "{origin}"
        );
    }
    assert!(Endpoint::parse_openai_compat("http://localhost:3456").is_ok());
    assert!(Endpoint::parse_openai_compat("http://[::1]:3456").is_ok());
    use axum::{Router, response::Redirect, routing::get};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/v1/models",
                get(|| async { Redirect::temporary("http://example.com/v1/models") }),
            ),
        )
        .await
        .unwrap();
    });
    assert_eq!(upstream_models(&endpoint).await, Err(Code::OmlxUnreachable));
    server.abort();
}

#[tokio::test]
async fn bootstrap_uses_installed_recommendation_instead_of_first_candidate() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let x = ConnectedFixture::new().await;
    x.scenario(json!({"recommendation":{"model_id":"real-model", "installed":true}}));
    x.f.host
        .bootstrap_core_with_candidates(Candidates {
            setup: None,
            candidates: vec![Candidate {
                endpoint: x.endpoint.clone(),
                identity: "omlx",
                authentication: "ready",
                models: vec!["other-chat".into(), "real-model".into()],
            }],
            key_from_local_settings: true,
        })
        .await
        .unwrap();
    let record = x.f.host.inner.lock().await.installation.clone().unwrap();
    assert_eq!(record.connection.unwrap().daily_model, "real-model");
}

#[test]
fn bootstrap_recommendation_requires_installed_candidate() {
    let models = vec!["first-chat".into(), "second-chat".into()];
    for recommendation in [
        json!({"model_id":"absent", "installed":true}),
        json!({"model_id":"second-chat", "installed":false}),
        json!({}),
    ] {
        assert_eq!(
            bootstrap_daily(&models, Some(&recommendation), None).as_deref(),
            Ok("first-chat")
        );
    }
    assert_eq!(
        bootstrap_daily(
            &models,
            Some(&json!({"model_id":"second-chat", "installed":true})),
            None,
        )
        .as_deref(),
        Ok("second-chat")
    );
    assert_eq!(
        bootstrap_daily(
            &models,
            Some(&json!({"model_id": "first-chat", "installed": true})),
            Some("second-chat")
        )
        .as_deref(),
        Ok("second-chat")
    );
    assert_eq!(
        bootstrap_daily(&models, None, Some("missing-27b")),
        Err(Code::ModelNotFound)
    );
}

#[tokio::test]
async fn auto_connect_uses_local_models_and_upstream_discovery() {
    let x = ConnectedFixture::new().await;
    x.installed().await;
    let discovery = x.f.host.candidates(None).await.unwrap();
    assert!(discovery.setup.is_none());
    assert!(discovery.key_from_local_settings);
    assert_eq!(discovery.candidates.len(), 1);
    assert_eq!(discovery.candidates[0].endpoint, "");
    assert_eq!(discovery.candidates[0].models, ["real-model"]);
    x.provision.no_key.store(true, Ordering::SeqCst);
    assert!(
        !x.f.host
            .candidates(None)
            .await
            .unwrap()
            .key_from_local_settings
    );
    let operation =
        x.f.host
            .connect(x.request(), Some("auto-without-key"))
            .await
            .unwrap();
    let done = x.f.complete(&operation).await;
    assert_eq!(done.setup_code, Some(crate::setup::SetupCode::AuthRequired));
    assert_eq!(done.setup_endpoint.as_deref(), Some(x.endpoint.as_str()));
    let view = serde_json::to_value(done.view()).unwrap();
    assert_eq!(view["setup_endpoint"], x.endpoint);
    let x = ConnectedFixture::new().await;
    x.installed().await;
    x.scenario(json!({"local_models": [
        {"omlx_id":"real-model", "kind":"chat", "size_bytes":42},
        {"omlx_id":"bge-m3-mlx-fp16", "kind":"embedding", "size_bytes":42}
    ]}));
    // No selected endpoint is needed for bootstrap; only iDoris discovers it.
    x.f.host.bootstrap_core().await.unwrap();
    assert_eq!(x.f.host.status().await.state, State::Running);
    let discovery = x.f.host.candidates(None).await.unwrap();
    let result = discovery.setup.unwrap();
    assert_eq!(result.endpoint, x.endpoint);
    assert!(matches!(result.mode, crate::setup::OmlxMode::Adopt));
    assert!(result.engine.installed);
    assert_eq!(
        x.keys()[0]["allowed_roles"],
        json!(["daily", "deep", "embed"])
    );
    x.f.host.shutdown().await.unwrap();
}

/// 随包 iDoris 升版本后（#2077 0.5.0→0.6.0），旧版本的回执要能升上去，不能让 lifecycle 整体起不来。
fn bundled_version() -> &'static str {
    IdorisLock::embedded().tag.trim_start_matches('v')
}
fn write_receipt(x: &ConnectedFixture, record: &Installation) {
    fs::write(
        x.f.host.root.join("installation.json"),
        serde_json::to_vec(record).unwrap(),
    )
    .unwrap();
}
fn reopen(x: &ConnectedFixture) -> io::Result<Arc<IdorisHost>> {
    let host = IdorisHost::open(
        x.f.host.root.clone(),
        x.f.host.managed.clone(),
        x.f.host.router.clone(),
        x.f.runtime.clone(),
        x.f.host.secrets.clone(),
    )?;
    Ok(host
        .with_provisioner(x.provision.clone(), x.data.clone(), x.upstream.clone())
        .unwrap())
}
fn older_receipt(x: &ConnectedFixture) -> Installation {
    let mut record = x.f.record.clone();
    record.version = "0.5.0".into();
    record
}

#[tokio::test]
async fn an_older_bundled_version_opens_as_not_installed_and_install_upgrades_it() {
    let x = ConnectedFixture::new().await;
    write_receipt(&x, &older_receipt(&x));
    let host = reopen(&x).expect("an older bundled version must not fail open");
    let status = host.status().await;
    assert_eq!(status.state, State::NotInstalled);
    assert_eq!(status.version, None);
    // restore must not try to start the old release (desired_running is true in the receipt).
    host.restore().await.unwrap();
    assert!(host.inner.lock().await.active.is_none());
    assert_eq!(host.status().await.state, State::NotInstalled);
    // Only open() reads an older receipt as not installed; committing one is still refused.
    assert_eq!(
        host.record_installation(older_receipt(&x)).await,
        Err(Code::InvalidRequest)
    );
    // The ordinary Install (the panel's button) installs the bundled version.
    let op = host
        .install(InstallRequest { consent: true }, Some("upgrade-1"))
        .await
        .unwrap();
    let done = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let op = host.operation(&op.operation_id).await.unwrap();
            if op.result.is_some() {
                break op;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done.result, Some(Outcome::Succeeded));
    assert_eq!(x.provision.downloads.load(Ordering::SeqCst), 1);
    let status = host.status().await;
    assert_eq!(status.version.as_deref(), Some(bundled_version()));
    assert_eq!(status.state, State::NotConfigured);
    let saved: Installation =
        serde_json::from_slice(&fs::read(host.root.join("installation.json")).unwrap()).unwrap();
    assert_eq!(saved.version, bundled_version());
    // The upgraded receipt opens normally next time.
    assert_eq!(
        reopen(&x).unwrap().status().await.state,
        State::NotConfigured
    );
}

#[tokio::test]
async fn an_older_bundled_version_is_upgraded_by_the_startup_bootstrap() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let x = ConnectedFixture::new().await;
    write_receipt(&x, &older_receipt(&x));
    let host = reopen(&x).unwrap();
    host.restore().await.unwrap();
    host.bootstrap_core_with_candidates(Candidates {
        setup: None,
        candidates: vec![Candidate {
            endpoint: x.endpoint.clone(),
            identity: "omlx",
            authentication: "ready",
            models: vec!["real-model".into()],
        }],
        key_from_local_settings: true,
    })
    .await
    .unwrap();
    let status = host.status().await;
    assert_eq!(status.state, State::Running);
    assert_eq!(status.version.as_deref(), Some(bundled_version()));
    assert_eq!(host.daily_model().await.as_deref(), Some("real-model"));
    let stop = host.submit(Action::Stop, None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        while host
            .operation(&stop.operation_id)
            .await
            .unwrap()
            .result
            .is_none()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_older_bundled_version_with_invalid_fields_is_still_rejected() {
    let x = ConnectedFixture::new().await;
    let invalid: [fn(&mut Installation); 5] = [
        |r| r.release_dir = PathBuf::from("relative/release"),
        |r| r.data_port = 0,
        |r| r.admin_port = r.data_port,
        |r| r.key_id = Some(format!("idk_{}", "a".repeat(64))),
        |r| r.omlx_url = Some("http://example.com:8000".into()),
    ];
    for (index, break_it) in invalid.into_iter().enumerate() {
        let mut record = older_receipt(&x);
        break_it(&mut record);
        write_receipt(&x, &record);
        let error = reopen(&x)
            .err()
            .unwrap_or_else(|| panic!("case {index} opened"));
        assert_eq!(error.to_string(), "invalid iDoris installation receipt");
    }
}

/// `~/.omlx/models` laid out like David's MacBook (11-26): every model one organisation
/// folder down, which iDoris v0.6.0 `models local` does not see.
fn nested_models_dir(x: &ConnectedFixture) -> PathBuf {
    let dir = x.f.host.root.join("omlx-models");
    for model in ["Qwen3-8B-4bit", "bge-m3-mlx-fp16"] {
        let path = dir.join("mlx-community").join(model);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("config.json"), "{}").unwrap();
    }
    // Not models: no config.json, a dot folder, and a symlinked model.
    fs::create_dir_all(dir.join("mlx-community/partial-download")).unwrap();
    fs::create_dir_all(dir.join(".cache/hidden-model")).unwrap();
    fs::write(dir.join(".cache/hidden-model/config.json"), "{}").unwrap();
    std::os::unix::fs::symlink(
        dir.join("mlx-community/Qwen3-8B-4bit"),
        dir.join("mlx-community/linked-model"),
    )
    .unwrap();
    dir
}

#[tokio::test]
async fn candidates_add_models_one_folder_down_when_the_idoris_scan_finds_no_chat_model() {
    let mut x = ConnectedFixture::new().await;
    x.installed().await;
    x.scenario(json!({"local_models": [
        {"omlx_id":"bge-m3-mlx-fp16", "kind":"embedding", "size_bytes":42}
    ]}));
    let dir = nested_models_dir(&x);
    Arc::get_mut(&mut x.f.host).unwrap().omlx_models_dir = Some(dir);
    let discovery = x.f.host.candidates(None).await.unwrap();
    assert_eq!(discovery.candidates[0].models, ["Qwen3-8B-4bit"]);
    // The endpoint is still left to iDoris's own discovery.
    assert_eq!(discovery.candidates[0].endpoint, "");
}

#[tokio::test]
async fn candidates_keep_the_idoris_scan_when_it_finds_a_chat_model() {
    let mut x = ConnectedFixture::new().await;
    x.installed().await;
    let dir = nested_models_dir(&x);
    Arc::get_mut(&mut x.f.host).unwrap().omlx_models_dir = Some(dir);
    let discovery = x.f.host.candidates(None).await.unwrap();
    assert_eq!(discovery.candidates[0].models, ["real-model"]);
}

#[tokio::test]
async fn candidates_stay_empty_without_models_in_either_layout() {
    let mut x = ConnectedFixture::new().await;
    x.installed().await;
    x.scenario(json!({"local_models": []}));
    Arc::get_mut(&mut x.f.host).unwrap().omlx_models_dir = Some(x.f.host.root.join("missing"));
    let discovery = x.f.host.candidates(None).await.unwrap();
    assert!(discovery.candidates[0].models.is_empty());
}

#[tokio::test]
async fn bootstrap_connects_and_starts_with_models_one_folder_down() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let mut x = ConnectedFixture::new().await;
    x.scenario(json!({"local_models": []}));
    let dir = nested_models_dir(&x);
    Arc::get_mut(&mut x.f.host).unwrap().omlx_models_dir = Some(dir);
    x.f.host.bootstrap_core().await.unwrap();
    assert_eq!(x.f.host.status().await.state, State::Running);
    assert_eq!(
        x.f.host.daily_model().await.as_deref(),
        Some("Qwen3-8B-4bit")
    );
    // connect checked the selection against the same list and bound embed too.
    assert_eq!(
        x.keys()[0]["allowed_roles"],
        json!(["daily", "deep", "embed"])
    );
    x.f.host.shutdown().await.unwrap();
}

/// Running managed iDoris whose oMLX serves `models` (chat or embedding by name).
async fn running_with(x: &ConnectedFixture, models: &[&str]) {
    x.installed().await;
    let local: Vec<serde_json::Value> = models
        .iter()
        .map(|m| {
            let kind = if m.starts_with("bge") {
                "embedding"
            } else {
                "chat"
            };
            json!({"omlx_id": m, "kind": kind, "size_bytes": 42})
        })
        .collect();
    x.scenario(json!({ "local_models": local }));
    x.f.host.bootstrap_core().await.unwrap();
    assert_eq!(x.f.host.status().await.state, State::Running);
}

#[tokio::test]
async fn lite_embedding_issues_one_embed_only_key_and_reuses_it() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let x = ConnectedFixture::new().await;
    // No running gateway: refused, nothing issued.
    assert!(matches!(
        x.f.host.lite_embedding().await,
        Err(Code::NotConfigured)
    ));
    running_with(&x, &["real-model", "bge-m3-mlx-fp16"]).await;
    let before = x.keys().len();
    let first = x.f.host.lite_embedding().await.unwrap();
    let keys = x.keys();
    assert_eq!(keys.len(), before + 1);
    let issued = keys.last().unwrap();
    assert_eq!(issued["allowed_roles"], json!(["embed"]));
    assert_eq!(issued["allowed_privacy"], json!(["local_only"]));
    let port = x.f.host.status().await.data_port.unwrap();
    assert_eq!(first.base_url, format!("http://127.0.0.1:{port}/v1"));
    // Reused: no second issue, same secret.
    let second = x.f.host.lite_embedding().await.unwrap();
    assert_eq!(x.keys().len(), before + 1);
    assert_eq!(second.api_key.as_str(), first.api_key.as_str());
    // Only the id is on disk.
    let saved = fs::read_to_string(x.f.host.root.join("lite-embed-key.json")).unwrap();
    assert!(saved.contains(issued["key_id"].as_str().unwrap()));
    assert!(!saved.contains(first.api_key.as_str()));
    // Gone from the keychain: issued again.
    x.data.delete(issued["key_id"].as_str().unwrap()).unwrap();
    x.f.host.lite_embedding().await.unwrap();
    assert_eq!(x.keys().len(), before + 2);
    assert_eq!(x.keys().last().unwrap()["allowed_roles"], json!(["embed"]));
    assert!(!format!("{first:?}").contains(first.api_key.as_str()));
    x.assert_safe();
    x.f.host.shutdown().await.unwrap();
}

#[tokio::test]
async fn lite_embedding_needs_the_embed_role() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let x = ConnectedFixture::new().await;
    running_with(&x, &["real-model"]).await;
    let before = x.keys().len();
    assert!(matches!(
        x.f.host.lite_embedding().await,
        Err(Code::NotConfigured)
    ));
    assert_eq!(x.keys().len(), before);
    x.f.host.shutdown().await.unwrap();
}

#[tokio::test]
async fn lite_embedding_issues_again_when_idoris_no_longer_has_the_saved_key() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let x = ConnectedFixture::new().await;
    running_with(&x, &["real-model", "bge-m3-mlx-fp16"]).await;
    let first = x.f.host.lite_embedding().await.unwrap();
    let issued = x.keys().len();
    let saved_id = || -> String {
        let body = fs::read_to_string(x.f.host.root.join("lite-embed-key.json")).unwrap();
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["key_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let id1 = saved_id();
    // Confirmed once in this run: not listed again.
    x.f.host.lite_embedding().await.unwrap();
    assert_eq!(x.keys().len(), issued);
    // A new daemon run after iDoris revoked it (or a reinstall with a new key database).
    let path = x.f.host.root.join("fake-keys.json");
    let mut keys: Vec<serde_json::Value> =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    for key in keys.iter_mut().filter(|k| k["key_id"] == id1.as_str()) {
        key["status"] = json!("revoked");
    }
    fs::write(&path, serde_json::to_string(&keys).unwrap()).unwrap();
    *x.f.host.lite_key_checked.lock().unwrap() = None;
    x.f.host.lite_embedding().await.unwrap();
    assert_eq!(x.keys().len(), issued + 1, "a revoked key is replaced");
    let id2 = saved_id();
    assert_ne!(id2, id1);
    assert_eq!(x.keys().last().unwrap()["allowed_roles"], json!(["embed"]));
    // Gone from iDoris altogether (a recreated key database): replaced as well.
    let keys: Vec<serde_json::Value> =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let kept: Vec<_> = keys
        .into_iter()
        .filter(|k| k["key_id"] != id2.as_str())
        .collect();
    let remaining = kept.len();
    fs::write(&path, serde_json::to_string(&kept).unwrap()).unwrap();
    *x.f.host.lite_key_checked.lock().unwrap() = None;
    x.f.host.lite_embedding().await.unwrap();
    assert_eq!(
        x.keys().len(),
        remaining + 1,
        "a key iDoris no longer has is replaced"
    );
    assert_eq!(x.keys().last().unwrap()["key_id"], json!(saved_id()));
    // Still active: kept.
    *x.f.host.lite_key_checked.lock().unwrap() = None;
    let id3 = saved_id();
    x.f.host.lite_embedding().await.unwrap();
    assert_eq!(saved_id(), id3);
    drop(first);
    x.assert_safe();
    x.f.host.shutdown().await.unwrap();
}

const UI26_SMALL: &str = "Qwen3-0.6B-4bit";
const UI26_SAVED: &str = "Qwen3.6-27B-MLX-6bit";

fn ui26_catalogue(recommendation: Option<&str>) -> serde_json::Value {
    let mut value = json!({"local_models": [
        {"omlx_id": UI26_SMALL, "kind": "chat", "size_bytes": 42},
        {"omlx_id": UI26_SAVED, "kind": "chat", "size_bytes": 42},
        {"omlx_id": "Hand-Deep", "kind": "chat", "size_bytes": 42},
        {"omlx_id": "bge-m3-mlx-fp16", "kind": "embedding", "size_bytes": 42}
    ]});
    if let Some(model) = recommendation {
        value["recommendation"] = json!({"model_id": model, "installed": true});
    }
    value
}

async fn ui26_chat(
    router: &ModelRouter,
    complexity: agent24_models::router::Complexity,
) -> Result<String, agent24_models::ModelError> {
    use agent24_models::router::TaskProfile;
    use agent24_models::{CompletionRequest, Msg};
    let served = router
        .complete_served(
            TaskProfile {
                complexity,
                ..TaskProfile::default()
            },
            &CompletionRequest {
                messages: vec![Msg::user("Hi")],
                model: None,
                tools: vec![],
                response_format: None,
                max_tokens: std::num::NonZeroU32::new(16),
                disable_thinking: true,
                idoris_headroom_confirmed: false,
                temperature: None,
                progress: None,
            },
            &tokio_util::sync::CancellationToken::new(),
        )
        .await?;
    served
        .response
        .model_id
        .ok_or_else(|| agent24_models::ModelError::Provider("missing model".into()))
}

/// The persisted 27B wins over an installed recommendation and the first catalogue row.
#[tokio::test]
async fn ui26_first_connect_uses_the_persisted_daily_model() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let x = ConnectedFixture::new().await;
    x.scenario(ui26_catalogue(Some(UI26_SMALL)));
    x.f.host.use_persisted_daily(UI26_SAVED.into());
    x.f.host.bootstrap_core().await.unwrap();
    assert_eq!(x.f.host.daily_model().await.as_deref(), Some(UI26_SAVED));
    assert_eq!(
        ui26_chat(&x.f.router, agent24_models::router::Complexity::Simple)
            .await
            .unwrap(),
        UI26_SAVED
    );
    x.f.host.shutdown().await.unwrap();
}

/// A saved model that is not in the catalogue is an error, not the first row.
#[tokio::test]
async fn ui26_missing_persisted_model_is_not_the_first_catalogue_row() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let x = ConnectedFixture::new().await;
    x.scenario(json!({"local_models": [
        {"omlx_id": UI26_SMALL, "kind": "chat", "size_bytes": 42}
    ]}));
    x.f.host.use_persisted_daily(UI26_SAVED.into());
    assert_eq!(x.f.host.bootstrap_core().await, Err(Code::ModelNotFound));
    assert_eq!(x.f.host.daily_model().await, None);
    x.f.host.shutdown().await.unwrap();
}

async fn ui26_stop(x: &ConnectedFixture) {
    let op = x.f.host.submit(Action::Stop, None).await.unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Succeeded));
}

#[tokio::test]
async fn ui26_old_auto_connect_is_calibrated_without_repeating_or_keeping_the_small_model() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let x = ConnectedFixture::new().await;
    x.scenario(ui26_catalogue(None));
    x.f.host.bootstrap_core().await.unwrap();
    assert_eq!(
        ui26_chat(&x.f.router, agent24_models::router::Complexity::Simple)
            .await
            .unwrap(),
        UI26_SMALL
    );
    ui26_stop(&x).await;
    let mut record: Installation =
        serde_json::from_slice(&fs::read(x.f.host.root.join("installation.json")).unwrap())
            .unwrap();
    record.connection.as_mut().unwrap().deep_model = Some("Hand-Deep".into());
    x.f.host.record_installation(record).await.unwrap();
    let keys = x.keys().len();
    x.f.host.use_persisted_daily("Not-Installed-27B".into());
    assert!(x.f.host.saved_daily_needs_hold("Not-Installed-27B").await);
    x.f.router
        .hold_ordinary_chat("saved chat model is not bound: Not-Installed-27B");
    assert_eq!(x.f.host.bootstrap_core().await, Err(Code::ModelNotFound));
    let blocked = ui26_chat(&x.f.router, agent24_models::router::Complexity::Simple)
        .await
        .unwrap_err();
    assert!(
        matches!(blocked, agent24_models::ModelError::Unavailable(ref reason) if reason.contains("not bound")),
        "{blocked}"
    );
    assert_eq!(x.f.host.bootstrap_core().await, Err(Code::ModelNotFound));
    assert_eq!(x.keys().len(), keys, "a missing model must not rotate keys");
    x.f.host.use_persisted_daily(UI26_SAVED.into());
    x.f.host.bootstrap_core().await.unwrap();
    x.f.router.release_ordinary_chat();
    let record = x.f.host.inner.lock().await.installation.clone().unwrap();
    assert_eq!(record.connection.as_ref().unwrap().daily_model, UI26_SAVED);
    assert_eq!(
        record.connection.as_ref().unwrap().deep_model.as_deref(),
        Some("Hand-Deep")
    );
    assert!(record.roles.contains(&Role::Embed));
    assert!(record.omlx_key_id.is_none());
    assert!(
        x.f.router
            .idoris_gateway()
            .unwrap()
            .embedding_available()
            .is_ok()
    );
    assert_eq!(
        ui26_chat(&x.f.router, agent24_models::router::Complexity::Simple)
            .await
            .unwrap(),
        UI26_SAVED
    );
    assert_eq!(
        ui26_chat(&x.f.router, agent24_models::router::Complexity::Complex)
            .await
            .unwrap(),
        "Hand-Deep"
    );
    assert_eq!(x.keys().len(), keys + 1);
    let after = x.keys().len();
    x.f.host.bootstrap_core().await.unwrap();
    assert_eq!(
        x.keys().len(),
        after,
        "a matched binding is not replaced again"
    );
    x.assert_safe();
    x.f.host.shutdown().await.unwrap();
}

#[tokio::test]
async fn ui26_manual_connection_is_not_rewritten() {
    let _serial = BOOTSTRAP_SERIAL.lock().await;
    let x = ConnectedFixture::new().await;
    x.scenario(ui26_catalogue(None));
    x.f.host.bootstrap_core().await.unwrap();
    ui26_stop(&x).await;
    let record = x.f.host.inner.lock().await.installation.clone().unwrap();
    let mut request = record.connection.unwrap();
    request.replace = true;
    let op =
        x.f.host
            .connect(request, Some("user-chose-small"))
            .await
            .unwrap();
    assert_eq!(x.f.complete(&op).await.result, Some(Outcome::Succeeded));
    let keys = x.keys().len();
    x.f.host.use_persisted_daily(UI26_SAVED.into());
    assert!(!x.f.host.saved_daily_needs_hold(UI26_SAVED).await);
    x.f.host.bootstrap_core().await.unwrap();
    assert_eq!(x.f.host.daily_model().await.as_deref(), Some(UI26_SMALL));
    assert_eq!(x.keys().len(), keys);
    x.f.host.shutdown().await.unwrap();
}
