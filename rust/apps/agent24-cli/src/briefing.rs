//! `agent24 briefing generate`：请守护进程取当天稿并交给 Sin90，打印返回的 JSON。

use std::time::Duration;

use clap::Subcommand;

const TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Subcommand)]
pub(crate) enum BriefingAction {
    /// 取当天的稿，请 Sin90 生成简报，并把返回的 JSON 打到标准输出
    Generate {
        /// 用户本地日期，YYYY-MM-DD。省略时用守护进程本机的本地日期
        #[arg(long)]
        date: Option<String>,
    },
}

pub(crate) async fn run(action: BriefingAction) -> Result<(), String> {
    let BriefingAction::Generate { date } = action;
    if let Some(date) = &date {
        let parsed = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .map_err(|_| "invalid_request: date 必须是 YYYY-MM-DD".to_owned())?;
        if parsed.format("%Y-%m-%d").to_string() != *date {
            return Err("invalid_request: date 必须是 YYYY-MM-DD".to_owned());
        }
    }
    let ep = super::connect().await?;
    let result = generate(&ep, date.as_deref()).await;
    super::finish(ep).await;
    result
}

async fn generate(ep: &super::Endpoint, date: Option<&str>) -> Result<(), String> {
    let body = match date {
        Some(date) => serde_json::to_vec(&serde_json::json!({ "date": date }))
            .map_err(|err| err.to_string())?,
        None => b"{}".to_vec(),
    };
    let reply = super::send_elevating(
        ep,
        reqwest::Method::POST,
        "/api/v1/briefings/generate",
        Some(body),
        TIMEOUT,
        true,
    )
    .await
    .map_err(send_error)?;
    let status = reply.status;
    let text = match reply.body {
        super::ReplyBody::Buffered(bytes) => {
            String::from_utf8(bytes).map_err(|_| "invalid_response: 响应不是 UTF-8".to_owned())?
        }
        super::ReplyBody::Legacy(response) => {
            response.text().await.map_err(|err| err.to_string())?
        }
    };
    if !text.trim().is_empty() {
        println!("{text}");
    }
    if status.is_success() {
        Ok(())
    } else {
        Err(format!("briefing generate failed: {}", status.as_u16()))
    }
}

fn send_error(err: super::SendError) -> String {
    let (code, message) = err.parts();
    format!("{code}: {message}")
}
