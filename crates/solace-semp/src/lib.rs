//! SEMP v2 monitor API client.
//!
//! Improvement over the .NET client: follows `meta.paging.nextPageUri`, so
//! VPNs with more than 1000 queues are listed completely. `SEMPHostName`
//! may list several hosts (HA pair): requests fail over to the next one.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

const PAGE_SIZE: u32 = 1000;
const MAX_PAGES: usize = 100;
/// Parallel SEMP requests when counting the flows of every queue.
const FLOW_WORKERS: usize = 16;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueInfo {
    pub queue_name: String,
    #[serde(default)]
    pub access_type: String,
    #[serde(default)]
    pub permission: String,
    /// Bound consumer flows (active and standby); browsers not included.
    /// `None`: not counted (not requested, or the request failed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumers: Option<u32>,
    /// Bound browser flows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browsers: Option<u32>,
}

/// One bound flow of a queue (`txFlows`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TxFlow {
    #[serde(default)]
    activity_state: String,
}

#[derive(Debug, Deserialize)]
struct FlowPage {
    #[serde(default)]
    data: Vec<TxFlow>,
    #[serde(default)]
    meta: FlowMeta,
}

#[derive(Debug, Default, Deserialize)]
struct FlowMeta {
    /// Size of the whole collection (may exceed the page).
    count: Option<u32>,
}

impl FlowPage {
    /// (consumers, browsers). Flows beyond the page count as consumers.
    fn counts(&self) -> (u32, u32) {
        let browsers = self.data.iter().filter(|f| f.activity_state.contains("browser")).count() as u32;
        let total = self.meta.count.unwrap_or(self.data.len() as u32).max(self.data.len() as u32);
        (total - browsers, browsers)
    }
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
    /// `<host>/SEMP/v2` of every configured host, in order.
    bases: Vec<String>,
    /// Host that answered last; requests start there.
    preferred: AtomicUsize,
    auth: String,
}

/// Outcome of one request to one host.
enum Failure {
    /// Host unreachable or failing (transport error, HTTP 5xx, not SEMP):
    /// the next host may answer.
    TryNext(anyhow::Error),
    /// The broker answered and refused (HTTP 4xx): other hosts of the same
    /// broker would answer the same.
    Final(anyhow::Error),
}

impl SempClient {
    /// `hosts` is the `SEMPHostName` value: one URL or a list separated by
    /// commas (e.g. the management URLs of an HA pair), tried in order.
    pub fn new(hosts: &str, user: &str, password: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build();
        let hosts = hosts.split([',', ';', ' ', '\t', '\r', '\n']).filter(|h| !h.is_empty()).map(str::to_string).collect();
        Self::with_hosts_agent(agent, hosts, user, password)
    }

    /// Already expanded host URLs, in use order.
    pub fn with_hosts(hosts: Vec<String>, user: &str, password: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build();
        Self::with_hosts_agent(agent, hosts, user, password)
    }

    fn with_hosts_agent(agent: ureq::Agent, hosts: Vec<String>, user: &str, password: &str) -> Self {
        let bases: Vec<String> = hosts.iter().map(|h| format!("{}/SEMP/v2", h.trim_end_matches('/'))).collect();
        for base in &bases {
            warn_plain_http(base);
        }
        let auth = format!("Basic {}", base64(format!("{user}:{password}").as_bytes()));
        Self { agent, bases, preferred: AtomicUsize::new(0), auth }
    }

    /// Host URL (`.../SEMP/v2`) that answered last.
    pub fn current_host(&self) -> Option<&str> {
        self.bases.get(self.preferred.load(Ordering::Relaxed)).map(String::as_str)
    }

    /// GET `path` (below `/SEMP/v2`) from the first host that answers,
    /// starting with the one that answered last.
    fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        anyhow::ensure!(!self.bases.is_empty(), "SEMPHostName is not configured");
        let start = self.preferred.load(Ordering::Relaxed);
        let mut errors = Vec::new();
        for k in 0..self.bases.len() {
            let i = (start + k) % self.bases.len();
            match self.request(&format!("{}{path}", self.bases[i])) {
                Ok(v) => {
                    if i != start && self.preferred.compare_exchange(start, i, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
                        tracing::info!(host = %self.bases[i], "SEMP host switched");
                    }
                    return Ok(v);
                }
                Err(Failure::Final(e)) => return Err(e),
                Err(Failure::TryNext(e)) => {
                    tracing::debug!(host = %self.bases[i], error = %e, "SEMP host failed");
                    errors.push(e.to_string());
                }
            }
        }
        if errors.len() == 1 {
            anyhow::bail!("{}", errors[0]);
        }
        anyhow::bail!("no SEMP host answered: {}", errors.join(" | "))
    }

    /// GET an absolute URL (paging links point at the host that answered).
    fn get_url<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T> {
        self.request(url).map_err(|(Failure::TryNext(e) | Failure::Final(e))| e)
    }

    fn request<T: serde::de::DeserializeOwned>(&self, url: &str) -> std::result::Result<T, Failure> {
        let resp = self
            .agent
            .get(url)
            .set("Authorization", &self.auth)
            .set("Accept", "application/json")
            .call()
            .map_err(|e| match e {
                ureq::Error::Status(code, resp) => {
                    let body = resp.into_string().unwrap_or_default();
                    let e = anyhow::anyhow!("SEMP HTTP {code}: {}", body.chars().take(300).collect::<String>());
                    if code >= 500 {
                        Failure::TryNext(e)
                    } else {
                        Failure::Final(e)
                    }
                }
                other => Failure::TryNext(anyhow::anyhow!("SEMP request failed: {other}")),
            })?;
        resp.into_json().context("invalid SEMP response").map_err(Failure::TryNext)
    }

    /// Fill in the bound consumer / browser flow counts of `queues`.
    ///
    /// SEMP v2 has no bind count attribute on the queue, so this costs one
    /// `txFlows` request per queue (`FLOW_WORKERS` in parallel). Call it
    /// only when the user asks, for the queues they look at. A failed
    /// count leaves `None` instead of failing the rest.
    pub fn count_consumers(&self, vpn: &str, queues: &mut [QueueInfo]) {
        use std::sync::Mutex;
        let counts: Vec<Mutex<Option<(u32, u32)>>> = queues.iter().map(|_| Mutex::new(None)).collect();
        // First queue alone: finds the answering host once, so the parallel
        // workers do not each wait on a host that is down.
        let next = AtomicUsize::new(1);
        if let Some(q) = queues.first() {
            match self.flow_counts(vpn, &q.queue_name) {
                Ok(c) => *counts[0].lock().unwrap() = Some(c),
                Err(e) => tracing::warn!(queue = %q.queue_name, error = %e, "cannot count queue flows"),
            }
        }
        std::thread::scope(|s| {
            for _ in 0..FLOW_WORKERS.min(queues.len()) {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(q) = queues.get(i) else { break };
                    match self.flow_counts(vpn, &q.queue_name) {
                        Ok(c) => *counts[i].lock().unwrap() = Some(c),
                        Err(e) => tracing::warn!(queue = %q.queue_name, error = %e, "cannot count queue flows"),
                    }
                });
            }
        });
        for (q, c) in queues.iter_mut().zip(counts) {
            if let Some((consumers, browsers)) = c.into_inner().unwrap() {
                q.consumers = Some(consumers);
                q.browsers = Some(browsers);
            }
        }
    }

    /// (consumers, browsers) bound to one queue.
    pub fn flow_counts(&self, vpn: &str, queue: &str) -> Result<(u32, u32)> {
        let path = format!(
            "/monitor/msgVpns/{}/queues/{}/txFlows?count={PAGE_SIZE}&select=activityState",
            encode_segment(vpn),
            encode_segment(queue)
        );
        Ok(self.get::<FlowPage>(&path)?.counts())
    }

    pub fn list_queues(&self, vpn: &str) -> Result<Vec<QueueInfo>> {
        let path = format!(
            "/monitor/msgVpns/{}/queues?count={PAGE_SIZE}&select=queueName,accessType,permission",
            encode_segment(vpn)
        );
        let mut page: Page = self.get(&path)?;
        let mut queues = Vec::new();
        for _ in 0..MAX_PAGES {
            queues.extend(std::mem::take(&mut page.data));
            match page.meta.paging.take().and_then(|p| p.next_page_uri) {
                Some(next) if !next.is_empty() => {
                    let base = self.current_host().unwrap_or_default();
                    page = self.get_url(&same_origin_page(base, &next)?)?
                }
                _ => break,
            }
        }
        queues.sort_by(|a, b| a.queue_name.cmp(&b.queue_name));
        Ok(queues)
    }
}

/// `scheme://authority` of `url`, lower-cased (empty for a relative URL).
fn origin(url: &str) -> String {
    match url.find("://") {
        Some(i) => {
            let rest = &url[i + 3..];
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            url[..i + 3 + end].to_ascii_lowercase()
        }
        None => String::new(),
    }
}

/// Paging link to request next. The broker's `nextPageUri` is followed with
/// the credentials, so it must stay on the host that answered (`base` =
/// `<host>/SEMP/v2`). A link naming another host (e.g. the broker's own name
/// behind a proxy or NAT) or a relative link is re-based onto `base`; a link
/// without `/SEMP/v2` is refused.
fn same_origin_page(base: &str, next: &str) -> Result<String> {
    if !origin(next).is_empty() && origin(next) == origin(base) {
        return Ok(next.to_string());
    }
    const API: &str = "/SEMP/v2";
    match next.find(API) {
        Some(i) => {
            let rebased = format!("{base}{}", &next[i + API.len()..]);
            if !origin(next).is_empty() {
                tracing::debug!(next, %rebased, "SEMP paging link names another host; staying on the configured host");
            }
            Ok(rebased)
        }
        None => anyhow::bail!("SEMP paging link `{next}` does not point at {base}; not following it"),
    }
}

/// Warn once per host when SEMP credentials go over plain HTTP.
fn warn_plain_http(base: &str) {
    use std::collections::HashSet;
    use std::sync::Mutex;
    static WARNED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    if !base.to_ascii_lowercase().starts_with("http://") {
        return;
    }
    let mut warned = WARNED.lock().unwrap_or_else(|e| e.into_inner());
    if warned.get_or_insert_with(HashSet::new).insert(base.to_string()) {
        tracing::warn!(host = %base, "SEMP over plain HTTP: the admin user and password are sent unencrypted; use https:// when the broker offers it");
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
    fn paging_links_stay_on_the_configured_host() {
        let base = "http://10.0.0.1:8080/SEMP/v2";
        let same = "http://10.0.0.1:8080/SEMP/v2/monitor/msgVpns/v/queues?count=1000&cursor=abc";
        assert_eq!(same_origin_page(base, same).unwrap(), same, "same host: unchanged");
        assert_eq!(
            same_origin_page(base, "HTTP://10.0.0.1:8080/SEMP/v2/x?c=1").unwrap(),
            "HTTP://10.0.0.1:8080/SEMP/v2/x?c=1",
            "scheme/host case does not matter"
        );
        assert_eq!(
            same_origin_page(base, "http://evil.example/SEMP/v2/monitor/q?cursor=1").unwrap(),
            "http://10.0.0.1:8080/SEMP/v2/monitor/q?cursor=1",
            "other host: re-based, credentials never leave the configured host"
        );
        assert_eq!(
            same_origin_page("https://proxy/solace/SEMP/v2", "http://broker:8080/SEMP/v2/monitor/q?c=2").unwrap(),
            "https://proxy/solace/SEMP/v2/monitor/q?c=2",
            "path prefix of the configured host is kept"
        );
        assert_eq!(
            same_origin_page(base, "/SEMP/v2/monitor/q?c=3").unwrap(),
            "http://10.0.0.1:8080/SEMP/v2/monitor/q?c=3",
            "relative link"
        );
        assert!(same_origin_page(base, "http://evil.example/steal").is_err());
    }

    /// Minimal HTTP server answering every request with `status` + `body`.
    fn serve(status: &'static str, body: &'static str) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let _ = write!(
                    s,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        port
    }

    fn dead_port() -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    }

    const PAGE: &str = r#"{"data":[{"queueName":"Q1","accessType":"exclusive","permission":"consume"}],"meta":{"responseCode":200}}"#;

    /// Down host and HTTP 5xx fail over; the answering host is kept.
    #[test]
    fn fails_over_to_the_next_host() {
        let (dead, busy, live) = (dead_port(), serve("503 Service Unavailable", "{}"), serve("200 OK", PAGE));
        let hosts = format!("http://127.0.0.1:{dead}, http://127.0.0.1:{busy}/, http://127.0.0.1:{live}");
        let c = SempClient::new(&hosts, "u", "p");
        let q = c.list_queues("default").unwrap();
        assert_eq!(q[0].queue_name, "Q1");
        assert_eq!(c.current_host(), Some(format!("http://127.0.0.1:{live}/SEMP/v2").as_str()));
        // Next request starts at the live host.
        assert!(c.list_queues("default").is_ok());
    }

    /// HTTP 4xx is the broker's answer: no failover, the error is returned.
    #[test]
    fn client_errors_do_not_fail_over() {
        let (denied, live) = (serve("401 Unauthorized", r#"{"meta":{"error":{"description":"denied"}}}"#), serve("200 OK", PAGE));
        let c = SempClient::new(&format!("http://127.0.0.1:{denied},http://127.0.0.1:{live}"), "u", "p");
        let e = c.list_queues("default").unwrap_err().to_string();
        assert!(e.contains("401"), "{e}");
        let all_down = SempClient::new(&format!("http://127.0.0.1:{}, http://127.0.0.1:{}", dead_port(), dead_port()), "u", "p");
        let e = all_down.list_queues("default").unwrap_err().to_string();
        assert!(e.contains("no SEMP host answered"), "{e}");
        assert!(SempClient::new("", "u", "p").list_queues("v").is_err());
    }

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
    fn counts_consumer_and_browser_flows() {
        let page: FlowPage = serde_json::from_str(
            r#"{"data":[{"activityState":"active-browser"},{"activityState":"active-consumer"},{"activityState":"inactive"}],
                "meta":{"count":3,"responseCode":200}}"#,
        )
        .unwrap();
        assert_eq!(page.counts(), (2, 1));
        let empty: FlowPage = serde_json::from_str(r#"{"data":[],"meta":{"count":0}}"#).unwrap();
        assert_eq!(empty.counts(), (0, 0));
        // Collection larger than the page: the rest counts as consumers.
        let big: FlowPage =
            serde_json::from_str(r#"{"data":[{"activityState":"active-browser"}],"meta":{"count":5}}"#).unwrap();
        assert_eq!(big.counts(), (4, 1));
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
