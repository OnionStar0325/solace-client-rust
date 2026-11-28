//! SEMP v2 monitor API client.
//!
//! Improvement over the .NET client: follows `meta.paging.nextPageUri`, so
//! VPNs with more than 1000 queues are listed completely.

use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

const PAGE_SIZE: u32 = 1000;
const MAX_PAGES: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueInfo {
    pub queue_name: String,
    #[serde(default)]
    pub access_type: String,
    #[serde(default)]
    pub permission: String,
}

#[derive(Debug, Deserialize)]
struct Page {
    #[serde(default)]
    data: Vec<QueueInfo>,
    #[serde(default)]
    meta: Meta,
}

#[derive(Debug, Default, Deserialize)]
struct Meta {
    #[serde(default)]
    paging: Option<Paging>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Paging {
    next_page_uri: Option<String>,
}

pub struct SempClient {
    agent: ureq::Agent,
    base: String,
    auth: String,
}

impl SempClient {
    /// `host` is the `SEMPHostName` value, e.g. `http://localhost:8080`.
    pub fn new(host: &str, user: &str, password: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build();
        let base = format!("{}/SEMP/v2", host.trim_end_matches('/'));
        let auth = format!("Basic {}", base64(format!("{user}:{password}").as_bytes()));
        Self { agent, base, auth }
    }

    pub fn list_queues(&self, vpn: &str) -> Result<Vec<QueueInfo>> {
        let mut url = format!(
            "{}/monitor/msgVpns/{}/queues?count={PAGE_SIZE}&select=queueName,accessType,permission",
            self.base,
            encode_segment(vpn)
        );
        let mut queues = Vec::new();
        for _ in 0..MAX_PAGES {
            let page: Page = self
                .agent
                .get(&url)
                .set("Authorization", &self.auth)
                .set("Accept", "application/json")
                .call()
                .map_err(|e| match e {
                    ureq::Error::Status(code, resp) => {
                        let body = resp.into_string().unwrap_or_default();
                        anyhow::anyhow!("SEMP HTTP {code}: {}", body.chars().take(300).collect::<String>())
                    }
                    other => anyhow::anyhow!("SEMP request failed: {other}"),
                })?
                .into_json()
                .context("invalid SEMP response")?;
            queues.extend(page.data);
            match page.meta.paging.and_then(|p| p.next_page_uri) {
                Some(next) if !next.is_empty() => url = next,
                _ => break,
            }
        }
        queues.sort_by(|a, b| a.queue_name.cmp(&b.queue_name));
        Ok(queues)
    }
}

/// Percent-encode one URL path segment (RFC 3986 unreserved kept).
pub fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_vpn_segment() {
        assert_eq!(encode_segment("a/b c"), "a%2Fb%20c");
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b"admin:admin"), "YWRtaW46YWRtaW4=");
        assert_eq!(base64(b"ab"), "YWI=");
    }

    #[test]
    fn parses_page() {
        let page: Page = serde_json::from_str(
            r#"{"data":[{"queueName":"Q1","accessType":"exclusive","permission":"consume"}],
                "meta":{"count":1,"paging":{"cursorQuery":"x","nextPageUri":"http://h/next"},"responseCode":200}}"#,
        )
        .unwrap();
        assert_eq!(page.data[0].queue_name, "Q1");
        assert_eq!(page.meta.paging.unwrap().next_page_uri.as_deref(), Some("http://h/next"));
    }
}
