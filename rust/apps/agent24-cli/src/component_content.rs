//! `components content`: the data files a component declares. Transfers run in
//! the resident daemon, even if this CLI exits.

use super::{Endpoint, attach_only_with_enrollment, execute_component, finish, resident_daemon};
use clap::Subcommand;
use reqwest::Method;
use std::time::Duration;

#[derive(Subcommand)]
pub(super) enum ContentAction {
    /// Show the catalog, installation state and active transfer
    List {
        #[arg(value_parser = name)]
        id: String,
    },
    /// Download and verify an item. Use "components content cancel <id> <item>" to stop it.
    Download {
        #[arg(value_parser = name)]
        id: String,
        #[arg(value_parser = name)]
        item: String,
    },
    /// Stop a transfer, keeping partial bytes for resume
    Cancel {
        #[arg(value_parser = name)]
        id: String,
        #[arg(value_parser = name)]
        item: String,
    },
    /// Delete the installed item and any partial download
    Remove {
        #[arg(value_parser = name)]
        id: String,
        #[arg(value_parser = name)]
        item: String,
    },
}

pub(super) fn name(value: &str) -> Result<String, String> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("expected lowercase letters, digits and hyphens".into());
    }
    Ok(value.to_owned())
}

/// `components ensure`: one line `id state [started] [lease=…] [url]`, or the JSON body.
/// Everyday, so there is no presence prompt.
pub(super) async fn ensure(
    ep: &Endpoint,
    id: &str,
    lease: Option<&str>,
    release: bool,
    json: bool,
) -> Result<(), String> {
    let mut request = serde_json::Map::new();
    if let Some(lease) = lease {
        request.insert("lease".into(), lease.into());
    }
    if release {
        request.insert("release".into(), true.into());
    }
    let reply = super::send_elevating(
        ep,
        Method::POST,
        &format!("/api/v1/components/{id}/ensure"),
        Some(serde_json::Value::Object(request).to_string().into_bytes()),
        Duration::from_secs(15),
        true,
    )
    .await
    .map_err(|e| e.parts().1)?;
    let status = reply.status;
    let body = reply.json_value().await;
    if !status.is_success() {
        return Err(format!(
            "daemon returned {status}: {}",
            body["error"]["message"].as_str().unwrap_or("no message")
        ));
    }
    if json {
        println!("{body}");
        return Ok(());
    }
    let mut line = format!(
        "{} {}",
        body["id"].as_str().unwrap_or("?"),
        body["state"].as_str().unwrap_or("?")
    );
    if body["started"] == true {
        line.push_str(" started");
    }
    if let Some(lease) = body["lease"].as_str() {
        line.push_str(&format!(" lease={lease}"));
    }
    if let Some(url) = body["ui"]["url"].as_str() {
        line.push_str(&format!(" {url}"));
    }
    println!("{line}");
    Ok(())
}

/// `components discover`: one line `id state started|already-starting`, or the JSON
/// body. Everyday, so there is no presence prompt.
pub(super) async fn discover(ep: &Endpoint, id: &str, json: bool) -> Result<(), String> {
    let reply = super::send_elevating(
        ep,
        Method::POST,
        &format!("/api/v1/components/{id}/discover"),
        None,
        Duration::from_secs(15),
        false,
    )
    .await
    .map_err(|e| e.parts().1)?;
    let status = reply.status;
    let body = reply.json_value().await;
    if !status.is_success() {
        return Err(format!(
            "daemon returned {status}: {}",
            body["error"]["message"].as_str().unwrap_or("no message")
        ));
    }
    if json {
        println!("{body}");
        return Ok(());
    }
    println!(
        "{} {} {}",
        body["id"].as_str().unwrap_or("?"),
        body["state"].as_str().unwrap_or("?"),
        if body["started"] == true {
            "started"
        } else {
            "already-starting"
        }
    );
    Ok(())
}

pub(super) async fn run(action: ContentAction, json: bool) -> Result<(), String> {
    let ep = resident_daemon(attach_only_with_enrollment(true).await?)?;
    let result = execute(&ep, action, json).await;
    finish(ep).await;
    result
}

pub(super) async fn execute(
    ep: &Endpoint,
    action: ContentAction,
    json: bool,
) -> Result<(), String> {
    let (method, path) = match &action {
        ContentAction::List { id } => (Method::GET, format!("/api/v1/components/{id}/content")),
        ContentAction::Download { id, item } => (
            Method::POST,
            format!("/api/v1/components/{id}/content/{item}/download"),
        ),
        ContentAction::Cancel { id, item } => (
            Method::POST,
            format!("/api/v1/components/{id}/content/{item}/cancel"),
        ),
        ContentAction::Remove { id, item } => (
            Method::DELETE,
            format!("/api/v1/components/{id}/content/{item}"),
        ),
    };
    let mut body = execute_component(ep, method, &path).await?;
    if json {
        println!("{body}");
        return Ok(());
    }
    if let ContentAction::Download { id, item } = action {
        let list = format!("/api/v1/components/{id}/content");
        while body["download"]["item"] == item {
            let progress = &body["download"];
            eprint!(
                "\r{item} {}/{} bytes",
                progress["received_bytes"], progress["total_bytes"]
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
            body = execute_component(ep, Method::GET, &list).await?;
        }
        eprintln!();
        if body["last_error"]["item"] == item {
            return Err(body["last_error"]["message"]
                .as_str()
                .unwrap_or("download failed")
                .into());
        }
        if !body["items"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|p| p["id"] == item && p["installed"] == true)
        }) {
            return Err(format!("{item} download cancelled"));
        }
        println!("{item} installed");
        return Ok(());
    }
    for item in body["items"].as_array().ok_or("missing content catalog")? {
        let id = item["id"].as_str().unwrap_or("?");
        let state = if item["installed"] == true {
            "installed"
        } else {
            "absent"
        };
        println!("{id:<16} {state:<10} {} bytes", item["bytes"]);
    }
    let progress = &body["download"];
    if let Some(item) = progress["item"].as_str() {
        println!(
            "{item} {}/{} bytes",
            progress["received_bytes"], progress["total_bytes"]
        );
    }
    if let Some(message) = body["last_error"]["message"].as_str() {
        eprintln!("{}: {message}", body["last_error"]["item"]);
    }
    Ok(())
}
