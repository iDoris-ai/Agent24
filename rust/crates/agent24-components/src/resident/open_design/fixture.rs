#![allow(clippy::unwrap_used)]

use super::*;
use crate::sign::Unsigned;
use std::sync::Arc;

pub(super) fn bundle(root: &Path) -> (OpenDesign, ResidentOptions) {
    let resources = root.join("Agent24.app/Contents/Resources");
    fs::create_dir_all(resources.join("backend")).unwrap();
    let opts = ResidentOptions {
        root: root.join("components"),
        platform: "darwin-arm64".into(),
        verifier: Arc::new(Unsigned),
        ready_timeout: Duration::from_secs(4),
        child_program: resources.join("backend/agent24d"),
        child_args: vec![],
    };

    let digest = sha256_hex(b"test");
    let manifest = json!({"version":"0.26.1","odSha":"f5beffcb43f473db26e0127db901127a5db7256d",
        "platform":"darwin","arch":"arm64","size":4,"sha256":digest,
        "url":format!("https://github.com/iDoris-ai/Agent24/releases/download/v1.0.0/open-design-0.26.1-f5beffc-darwin-arm64-{}.tar.gz",&digest[..12])});
    fs::write(
        resources.join("open-design-component.json"),
        manifest.to_string(),
    )
    .unwrap();
    let mut loaded = OpenDesign::embedded(&opts).unwrap();
    loaded.state = root.join("creative/open-design");
    (loaded, opts)
}

pub(super) fn tree(root: &Path) {
    for dir in TREES {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for path in REQUIRED {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), br#"{"version":"0.26.1"}"#).unwrap();
    }
}

pub(super) fn install_tree(od: &mut OpenDesign, opts: &ResidentOptions) -> PathBuf {
    let asset = od.asset.as_mut().unwrap();
    asset.url = "http://127.0.0.1:0/never".into();
    let install = asset.directory(&opts.root.join("open-design"));
    tree(&install);
    fs::write(
        install.join(MARKER),
        json!({"sha256":asset.sha256,"entrySha256":entry_hashes(&install).unwrap()}).to_string(),
    )
    .unwrap();
    install
}

#[cfg(feature = "test-support")]
impl crate::ResidentRegistry {
    pub fn with_installed_open_design(root: &Path) -> Self {
        let (mut od, opts) = bundle(root);
        install_tree(&mut od, &opts);
        let mut registry = Self::default();
        let component = crate::ResidentComponent::with_closing(
            super::super::ResidentLock::OpenDesign(Box::new(od)),
            opts,
            registry.closing.clone(),
        )
        .unwrap();
        registry.components.insert("open-design".into(), component);
        registry
    }
}
