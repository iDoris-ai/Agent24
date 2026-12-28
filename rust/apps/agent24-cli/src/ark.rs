//! Ark pack transfers run in the resident daemon, even if this CLI exits.

use super::{Endpoint, attach_only_with_enrollment, execute_component, finish, resident_daemon};
use clap::Subcommand;
use reqwest::Method;
use std::time::Duration;

#[derive(Subcommand)]
pub(super) enum Action {
    /// List, download, cancel or remove a pack by its catalog id
    Packs {
        #[command(subcommand)]
        action: PackAction,
        /// Print the immediate daemon response, without waiting for the download
        #[arg(long, global = true)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub(super) enum PackAction {
    /// Show the catalog, installation state and active transfer
    List,
    /// Download and verify a pack. Use "ark packs cancel <id>" to stop it.
    Download {
        #[arg(value_parser = pack_id)]
        id: String,
    },
    /// Stop a transfer, keeping partial bytes for resume
    Cancel {
        #[arg(value_parser = pack_id)]
        id: String,
    },
    /// Delete the installed pack and any partial download
    Remove {
        #[arg(value_parser = pack_id)]
        id: String,
    },
}

fn pack_id(id: &str) -> Result<String, String> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
        return Err("invalid Ark pack id".into());
    }
    Ok(id.to_owned())
}

pub(super) async fn run(action: Action) -> Result<(), String> {
    let ep = resident_daemon(attach_only_with_enrollment(true).await?)?;
    let result = execute(&ep, action).await;
    finish(ep).await;
    result
}

pub(super) async fn execute(ep: &Endpoint, action: Action) -> Result<(), String> {
    let Action::Packs { action, json } = action;
    let (method, path) = match &action {
        PackAction::List => (Method::GET, "/api/v1/components/ark/packs".to_owned()),
        PackAction::Download { id } => (
            Method::POST,
            format!("/api/v1/components/ark/packs/{id}/download"),
        ),
        PackAction::Cancel { id } => (
            Method::POST,
            format!("/api/v1/components/ark/packs/{id}/cancel"),
        ),
        PackAction::Remove { id } => (Method::DELETE, format!("/api/v1/components/ark/packs/{id}")),
    };
    let mut body = execute_component(ep, method, &path).await?;
    if json {
        println!("{body}");
        return Ok(());
    }
    if let PackAction::Download { id } = action {
        while body["download"]["pack"] == id {
            let progress = &body["download"];
            eprint!(
                "\r{id} {}/{} bytes",
                progress["received_bytes"], progress["total_bytes"]
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
            body = execute_component(ep, Method::GET, "/api/v1/components/ark/packs").await?;
        }
        eprintln!();
        if body["last_error"]["pack"] == id {
            return Err(body["last_error"]["message"]
                .as_str()
                .unwrap_or("download failed")
                .into());
        }
        if !body["packs"].as_array().is_some_and(|packs| {
            packs
                .iter()
                .any(|p| p["id"] == id && p["installed"] == true)
        }) {
            return Err(format!("{id} download cancelled"));
        }
        println!("{id} installed");
        return Ok(());
    }
    for pack in body["packs"].as_array().ok_or("missing Ark catalog")? {
        let id = pack["id"].as_str().unwrap_or("?");
        let state = if pack["installed"] == true {
            "installed"
        } else {
            "absent"
        };
        println!("{id:<16} {state:<10} {} bytes", pack["bytes"]);
    }
    let progress = &body["download"];
    if let Some(id) = progress["pack"].as_str() {
        println!(
            "{id} {}/{} bytes",
            progress["received_bytes"], progress["total_bytes"]
        );
    }
    if let Some(message) = body["last_error"]["message"].as_str() {
        eprintln!("{}: {message}", body["last_error"]["pack"]);
    }
    Ok(())
}
