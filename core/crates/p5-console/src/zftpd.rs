//! zftpd's web API on the console. Its "zhttp" build (1.6.0 and newer) can
//! fetch a URL itself, which is how a download goes straight to the console
//! without passing through this machine. Everything here is one JSON call;
//! the transfer is the console's.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::time::Duration;

/// What the API answered: whether the HTTP call succeeded, and the body.
pub struct Answer {
    pub ok: bool,
    pub status: u16,
    pub text: String,
    pub data: Option<Value>,
}

impl Answer {
    /// The readable reason, as the console gave it.
    pub fn why(&self) -> String {
        let said = self
            .data
            .as_ref()
            .and_then(|data| {
                data.get("error")
                    .or_else(|| data.get("message"))
                    .and_then(Value::as_str)
            })
            .map(str::to_string);
        said.filter(|s| !s.is_empty())
            .or_else(|| {
                Some(self.text.chars().take(200).collect::<String>())
                    .filter(|t: &String| !t.trim().is_empty())
            })
            .unwrap_or_else(|| format!("HTTP {}", self.status))
    }

    /// zftpd says `ok: true` in the body of a call that worked.
    pub fn said_ok(&self) -> bool {
        self.ok
            && self
                .data
                .as_ref()
                .and_then(|data| data.get("ok").and_then(Value::as_bool))
                .unwrap_or(false)
    }
}

async fn fetch(
    client: &reqwest::Client,
    ip: &str,
    port: u16,
    path: &str,
    method: &str,
    body: Option<Value>,
    token: &str,
) -> Result<Answer> {
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut request = client
        .request(method, format!("http://{ip}:{port}{path}"))
        .timeout(Duration::from_secs(10));
    if !token.is_empty() {
        request = request.header("X-CSRF-Token", token);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    Ok(Answer {
        ok: status.is_success(),
        status: status.as_u16(),
        data: serde_json::from_str(&text).ok(),
        text,
    })
}

/// The message for a console whose FTP daemon has no web API, which is most
/// of them: the feature needs the right build running there.
pub fn no_api(ip: &str, port: u16) -> String {
    format!(
        "zftpd on {ip}:{port} has no web API - direct downloads need the zftpd 1.6.0+ \"zhttp\" build running on the console"
    )
}

/// Whether the API is there, and the CSRF token its pages carry. Every call
/// that changes something needs that token.
pub async fn connect(client: &reqwest::Client, ip: &str, port: u16) -> Result<(String, String)> {
    let status = fetch(client, ip, port, "/api/status", "GET", None, "")
        .await
        .map_err(|_| anyhow!(no_api(ip, port)))?;
    if !status.said_ok() {
        return Err(anyhow!(no_api(ip, port)));
    }
    let version = status
        .data
        .as_ref()
        .and_then(|d| d.get("version").and_then(Value::as_str))
        .unwrap_or("?")
        .to_string();
    let index = fetch(client, ip, port, "/", "GET", None, "").await?;
    Ok((version, csrf_token(&index.text).unwrap_or_default()))
}

/// The token out of the page's own meta tag, in either attribute order.
pub fn csrf_token(html: &str) -> Option<String> {
    for tag in html.split('<') {
        let lower = tag.to_ascii_lowercase();
        if !lower.starts_with("meta") || !lower.contains("csrf-token") {
            continue;
        }
        let at = lower.find("content=")?;
        let rest = &tag[at + "content=".len()..];
        let quote = rest.chars().next()?;
        let value = if quote == '"' || quote == '\'' {
            rest[1..].split(quote).next()?
        } else {
            rest.split([' ', '>', '/']).next()?
        };
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// Asks the console to fetch a URL into one of its folders. The id it answers
/// with is what `transfers` is then watched for.
pub async fn start_download(
    client: &reqwest::Client,
    ip: &str,
    port: u16,
    token: &str,
    url: &str,
    destination: &str,
) -> Result<Value> {
    let answer = fetch(
        client,
        ip,
        port,
        "/api/download/start",
        "POST",
        Some(json!({ "url": url, "dst": destination })),
        token,
    )
    .await?;
    if !answer.said_ok() {
        return Err(anyhow!("Console refused the download: {}", answer.why()));
    }
    answer.data.ok_or_else(|| anyhow!("the console answered nothing"))
}

/// Every transfer the console is running.
pub async fn transfers(client: &reqwest::Client, ip: &str, port: u16) -> Result<Vec<Value>> {
    let answer = fetch(client, ip, port, "/api/download/status", "GET", None, "").await?;
    Ok(answer
        .data
        .and_then(|data| data.get("downloads").and_then(Value::as_array).cloned())
        .unwrap_or_default())
}

pub async fn cancel_download(
    client: &reqwest::Client,
    ip: &str,
    port: u16,
    token: &str,
    id: &Value,
) -> Result<()> {
    fetch(
        client,
        ip,
        port,
        "/api/download/cancel",
        "POST",
        Some(json!({ "id": id })),
        token,
    )
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_is_found_whichever_way_the_page_writes_it() {
        assert_eq!(
            csrf_token(r#"<html><meta name="csrf-token" content="abc123"></html>"#).as_deref(),
            Some("abc123")
        );
        assert_eq!(
            csrf_token(r#"<meta content='xyz' name='csrf-token'>"#).as_deref(),
            Some("xyz")
        );
        assert_eq!(csrf_token("<html><body>no token here</body></html>"), None);
        assert_eq!(csrf_token(r#"<meta name="csrf-token" content="">"#), None);
    }

    #[test]
    fn an_answer_says_why_in_the_consoles_own_words() {
        let refused = Answer {
            ok: false,
            status: 400,
            text: "{\"error\":\"no space left\"}".into(),
            data: Some(json!({ "error": "no space left" })),
        };
        assert_eq!(refused.why(), "no space left");
        assert!(!refused.said_ok());

        // Nothing readable in the body falls back to the status.
        let blank = Answer {
            ok: false,
            status: 502,
            text: "   ".into(),
            data: None,
        };
        assert_eq!(blank.why(), "HTTP 502");

        let fine = Answer {
            ok: true,
            status: 200,
            text: "{\"ok\":true}".into(),
            data: Some(json!({ "ok": true })),
        };
        assert!(fine.said_ok());
    }
}
