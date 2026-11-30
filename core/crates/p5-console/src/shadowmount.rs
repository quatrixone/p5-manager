//! ShadowMountPlus on the console: the HTTP API behind the game Library. It
//! takes POSTs with a JSON body under `/api/v1`, and says what went wrong in
//! the body rather than the status code - `status: 0` is the only success.
//!
//! The core proxies it instead of letting the browser call the console: no
//! mixed content, and a destructive call is checked here first.

use anyhow::Result;
use serde_json::{json, Value};
use std::time::Duration;

/// What ShadowMountPlus listens on when its settings were not changed.
pub const DEFAULT_PORT: u16 = 10101;

/// Why a call did not succeed, as the route layer wants to answer it:
/// `Unreachable` is the console (502, with the diagnosis), `Refused` is
/// ShadowMount itself saying no.
#[derive(Debug)]
pub enum Error {
    Unreachable(String),
    Refused { not_found: bool, message: String },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(message) | Self::Refused { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

/// One call. `timeout` is the caller's, because a copy between volumes takes
/// as long as the game is big while `/version` answers at once.
pub async fn call(
    client: &reqwest::Client,
    ip: &str,
    port: u16,
    route: &str,
    body: Value,
    timeout: Duration,
) -> Result<Value, Error> {
    let url = format!("http://{ip}:{port}/api/v1{route}");
    let response = client
        .post(&url)
        .json(&body)
        .timeout(timeout)
        .send()
        .await
        .map_err(|_| {
            Error::Unreachable(format!(
                "ShadowMount API is not reachable on {ip}:{port} - is ShadowMountPlus running on the console?"
            ))
        })?;
    let status = response.status().as_u16();
    let answer: Value = response
        .json()
        .await
        .map_err(|_| Error::Unreachable(format!("ShadowMount answered HTTP {status} without JSON")))?;
    let code = answer.get("status").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 {
        return Err(Error::Refused {
            not_found: status == 404,
            message: answer
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("ShadowMount error {code}")),
        });
    }
    Ok(answer)
}

/// The same call with no body, which is most of them.
pub async fn get(client: &reqwest::Client, ip: &str, port: u16, route: &str) -> Result<Value, Error> {
    call(client, ip, port, route, json!({}), Duration::from_secs(20)).await
}

/// A title's icon, as the bytes the browser gets. Not under `/api/v1`'s JSON
/// shape: it answers with the image itself.
pub async fn icon(client: &reqwest::Client, ip: &str, port: u16, title_id: &str) -> Result<Vec<u8>> {
    let url = format!("http://{ip}:{port}/api/v1/games/icon?title_id={title_id}&size=thumb");
    let response = client.get(url).timeout(Duration::from_secs(15)).send().await?;
    let is_image = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|kind| kind.starts_with("image/"));
    if !response.status().is_success() || !is_image {
        anyhow::bail!("the console has no icon for {title_id}");
    }
    Ok(response.bytes().await?.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_unreachable_console_says_so_rather_than_failing_blankly() {
        let client = reqwest::Client::new();
        // 10.255.255.1 is routable and answers nothing, so this is the
        // timeout path rather than a refused connection.
        let error = call(
            &client,
            "10.255.255.1",
            DEFAULT_PORT,
            "/version",
            json!({}),
            Duration::from_millis(300),
        )
        .await
        .expect_err("nothing is listening there");
        assert!(matches!(error, Error::Unreachable(_)));
        assert!(error.to_string().contains("ShadowMountPlus"));
    }
}
