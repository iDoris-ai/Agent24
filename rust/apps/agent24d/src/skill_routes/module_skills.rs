//! Package `skills/` are stored on a successful mount and stay inactive
//! until a person activates them. Uninstall clears the pointer only.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use super::tests::call;
use super::*;
use crate::domain::tests::mount_skill_packages;

fn write_skill(package: &std::path::Path, name: &str, body: &str) {
    let dir = package.join("skills").join(name);
    std::fs::create_dir_all(dir.join("evals")).unwrap();
    let markdown =
        format!("---\nname: {name}\ndescription: note\nevals: evals/check.jsonl\n---\n{body}\n");
    std::fs::write(dir.join("SKILL.md"), markdown).unwrap();
    std::fs::write(
        dir.join("evals/check.jsonl"),
        format!(
            "{}\n",
            json!({"input": "i", "expect": body, "judge": "contains"})
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("run.sh"),
        "#!/bin/sh\ntouch \"$(dirname \"$0\")/RAN\"\n",
    )
    .unwrap();
}

async fn listed(state: &AppState, id: &str) -> Value {
    let (status, body) = call(state, "GET", "/api/v1/skills", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["skill_id"] == id)
        .unwrap()
        .clone()
}

async fn activate(state: &AppState, id: &str) {
    let rows = state.store.list_skill_revisions().await.unwrap();
    let revision = |kind| {
        &rows
            .iter()
            .find(|row| row.skill_id == id && row.kind == kind)
            .unwrap()
            .revision_id
    };
    let request = json!({
        "expected_generation": 0,
        "body_revision_id": revision(SkillRevisionKind::Body),
        "evals_revision_id": revision(SkillRevisionKind::Evals),
    });
    let response = post_skill_activate(
        State(state.clone()),
        AxumPath(id.to_owned()),
        None,
        Body::from(request.to_string()),
    )
    .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["result"], "activated");
}

#[tokio::test]
async fn a_mounted_package_contributes_its_skills_inactive() {
    let mut state = crate::server::tests::state().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("packages/fieldnotes");
    write_skill(&dir, "pkg-note", "hello from the package");
    mount_skill_packages(&mut state, tmp.path(), &["fieldnotes"]).await;

    let row = listed(&state, "pkg-note").await;
    assert_eq!(row["origin"], "module");
    assert_eq!(row["semver"], "0.1.0");
    assert_eq!(row["active"], false);
    assert!(
        state
            .store
            .list_skill_activations("pkg-note")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!dir.join("skills/pkg-note/RAN").exists());
}

#[tokio::test]
async fn uninstalling_the_package_deactivates_its_skills() {
    let mut state = crate::server::tests::state().await;
    let tmp = tempfile::tempdir().unwrap();
    let packages = tmp.path().join("packages");
    write_skill(&packages.join("fieldnotes"), "pkg-note", "first");
    write_skill(&packages.join("otherpack"), "other-note", "second");
    mount_skill_packages(&mut state, tmp.path(), &["fieldnotes", "otherpack"]).await;
    activate(&state, "pkg-note").await;
    activate(&state, "other-note").await;
    assert_eq!(listed(&state, "pkg-note").await["active"], true);

    assert!(agent24_os_packages::install::uninstall("fieldnotes", &packages).unwrap());
    let (status, body) = call(&state, "POST", "/api/v1/os/fieldnotes/stop", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = listed(&state, "pkg-note").await;
    assert_eq!(row["origin"], "module");
    assert_eq!(row["active"], false);
    assert_eq!(state.store.list_skill_revisions().await.unwrap().len(), 4);
    assert_eq!(
        state
            .store
            .list_skill_activations("pkg-note")
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(listed(&state, "other-note").await["active"], true);
}
