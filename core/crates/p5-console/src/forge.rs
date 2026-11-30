//! PS5 Dump Forge, on the console: the program that converts a game there, and
//! the reason the core needs no conversion code of its own. It serves its whole
//! REST API on one port, so this is one function and a port number.

use anyhow::Result;
use serde_json::Value;
use std::time::Duration;

/// PS5 Dump Forge serves its whole REST API here.
pub const FORGE_PORT: u16 = 8095;

/// One request through to PS5 Dump Forge on the console.
pub async fn request(
    client: &reqwest::Client,
    ip: &str,
    tail: &str,
    method: &str,
    body: Option<Value>,
) -> Result<(u16, String)> {
    let url = format!("http://{ip}:{FORGE_PORT}/api/{tail}");
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut request = client.request(method, url).timeout(Duration::from_secs(60));
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status().as_u16();
    Ok((status, response.text().await?))
}
