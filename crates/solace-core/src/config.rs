//! `connectioninfo.json` model.
//!
//! The file format is compatible with the original .NET SolaceClient:
//!
//! * multi-profile form: `{ "ConnInfoList": [ {...}, ... ], "TimeKeyVariable": ..., "ExcludePatterns": [...] }`
//! * legacy single-profile form: `{ "HostName": ..., "VPNName": ..., ... }`
//!
//! New optional keys (`MaxRecords`, `ReplyTimeoutMs`, `RequestTimeoutMs`,
//! `SolclientLibrary`) have sensible defaults, so old files keep working.

use std::path::Path;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_RECORDS: usize = 5_000;
pub const DEFAULT_REPLY_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_SPOOL_MAX_MB: u64 = 2_048;
pub const DEFAULT_SPOOL_SEGMENT_MB: u64 = 256;
pub const DEFAULT_HOT_MAX_MB: u64 = 256;

/// Most broker hosts one `HostName` may expand to (octet patterns included).
pub const MAX_HOSTS: usize = 7;
/// Most SEMP URLs one `SEMPHostName` may expand to.
pub const MAX_SEMP_HOSTS: usize = 32;

/// Connect / reconnect behaviour of a messaging session (Solace session
/// properties). Global in `Reconnect`, optionally overridden per profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ReconnectConfig {
    /// Timeout of one connect attempt (`SESSION_CONNECT_TIMEOUT_MS`).
    pub connect_timeout_ms: u32,
    /// Extra passes over the host list for the first connect; -1 = forever
    /// (`SESSION_CONNECT_RETRIES`).
    pub connect_retries: i32,
    /// Attempts on one host before moving to the next; -1 = forever
    /// (`SESSION_CONNECT_RETRIES_PER_HOST`).
    pub connect_retries_per_host: i32,
    /// Passes over the host list after the connection was lost; -1 =
    /// forever, 0 = no reconnect (`SESSION_RECONNECT_RETRIES`).
    pub reconnect_retries: i32,
    /// Wait between attempts (`SESSION_RECONNECT_RETRY_WAIT_MS`).
    pub reconnect_retry_wait_ms: u32,
}

impl Default for ReconnectConfig {
    fn default() -> Self {
        Self {
            connect_timeout_ms: 10_000,
            connect_retries: 0,
            connect_retries_per_host: 0,
            reconnect_retries: 3,
            reconnect_retry_wait_ms: 3_000,
        }
    }
}

impl ReconnectConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(self.connect_timeout_ms > 0, "ConnectTimeoutMs must be greater than 0");
        for (name, v) in [
            ("ConnectRetries", self.connect_retries),
            ("ConnectRetriesPerHost", self.connect_retries_per_host),
            ("ReconnectRetries", self.reconnect_retries),
        ] {
            anyhow::ensure!(v >= -1, "{name} must be -1 (forever) or more");
        }
        Ok(())
    }
}

/// One broker connection profile.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ConnectionInfo {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub alias: String,
    /// One host or a failover list (`tcp://a:55555, tcp://b:55555`), tried in order.
    pub host_name: String,
    #[serde(rename = "VPNName")]
    pub vpn_name: String,
    pub queue_name: String,
    pub user_name: String,
    pub password: String,
    /// SEMP v2 URL, or a list (e.g. both brokers of an HA pair) tried in order.
    #[serde(rename = "SEMPHostName")]
    pub semp_host_name: String,
    pub reply_queue_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_key_variable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_patterns: Option<Vec<String>>,
    /// Profile's own connect / reconnect settings; `None` = global `Reconnect`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reconnect: Option<ReconnectConfig>,
}

/// Like the derived `Debug`, but never prints the password, so a profile
/// written to a log or an error message does not leak it.
impl std::fmt::Debug for ConnectionInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let password = if self.password.is_empty() { "" } else { "***" };
        f.debug_struct("ConnectionInfo")
            .field("alias", &self.alias)
            .field("host_name", &self.host_name)
            .field("vpn_name", &self.vpn_name)
            .field("queue_name", &self.queue_name)
            .field("user_name", &self.user_name)
            .field("password", &password)
            .field("semp_host_name", &self.semp_host_name)
            .field("reply_queue_name", &self.reply_queue_name)
            .field("time_key_variable", &self.time_key_variable)
            .field("exclude_patterns", &self.exclude_patterns)
            .field("reconnect", &self.reconnect)
            .finish()
    }
}

impl ConnectionInfo {
    /// Text shown in tab titles and pickers.
    pub fn display_name(&self) -> &str {
        if self.alias.is_empty() {
            &self.host_name
        } else {
            &self.alias
        }
    }

    /// Hosts of `HostName` in use order: list entries separated by commas,
    /// semicolons or white space; IPv4 octet patterns (`10.0.0,1.1-3`)
    /// expanded (see [`crate::hosts`]). At most [`MAX_HOSTS`].
    pub fn hosts(&self) -> Result<Vec<String>> {
        crate::hosts::expand(&self.host_name, MAX_HOSTS).context("HostName")
    }

    /// Host list in the form the Solace API takes (`a,b,c`).
    pub fn session_host(&self) -> Result<String> {
        Ok(self.hosts()?.join(","))
    }

    /// SEMP URLs of `SEMPHostName` in use order (same syntax as `HostName`).
    pub fn semp_hosts(&self) -> Result<Vec<String>> {
        crate::hosts::expand(&self.semp_host_name, MAX_SEMP_HOSTS).context("SEMPHostName")
    }

    /// Effective connect / reconnect settings (profile, else defaults).
    pub fn reconnect_settings(&self) -> ReconnectConfig {
        self.reconnect.unwrap_or_default()
    }

    /// Validate fields required for a messaging session.
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(!self.hosts()?.is_empty(), "HostName must be non-empty");
        if let Some(r) = &self.reconnect {
            r.validate()?;
        }
        anyhow::ensure!(!self.vpn_name.trim().is_empty(), "VPNName must be non-empty");
        anyhow::ensure!(!self.user_name.trim().is_empty(), "UserName must be non-empty");
        Ok(())
    }

    pub fn exclude_patterns(&self) -> &[String] {
        self.exclude_patterns.as_deref().unwrap_or(&[])
    }
}

/// Whole configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppConfig {
    #[serde(rename = "ConnInfoList")]
    pub connections: Vec<ConnectionInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_key_variable: Option<String>,
    pub exclude_patterns: Vec<String>,
    /// Kept for file compatibility with the .NET client (row height of the queue grid).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum_row_height: Option<u32>,
    /// Maximum number of records kept per message log (ring buffer).
    pub max_records: usize,
    /// How long `Send` waits for a reply when "Listen reply" is on.
    pub reply_timeout_ms: u64,
    /// Timeout of request/reply (`SendRequest`).
    pub request_timeout_ms: u64,
    /// `libsolclient` (`.dll` / `.so` / `.dylib`) file, or the folder that contains it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub solclient_library: Option<String>,
    /// Browse mode writes received messages to a spool file on disk and keeps
    /// only the newest ones in memory. `false` = memory only (`MaxRecords`).
    pub spool_enabled: bool,
    /// Spool directory (default: per-user data dir `solace-client/spool`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spool_dir: Option<String>,
    /// Disk budget per browse run; oldest segments are deleted beyond it.
    pub spool_max_mb: u64,
    /// Size of one spool segment file.
    pub spool_segment_mb: u64,
    /// Memory budget of the in-memory "hot" window of the browse log
    /// (the record count is also capped by `MaxRecords`).
    pub hot_max_mb: u64,
    /// Named collection filters for browsing (GUI presets, `--collect NAME`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub collectors: Vec<CollectorConfig>,
    /// Connect / reconnect settings of profiles without their own `Reconnect`.
    #[serde(skip_serializing_if = "ReconnectConfig::is_default")]
    pub reconnect: ReconnectConfig,
}

/// Collection filter: browsed messages whose body matches any of the
/// `Patterns` (regular expressions) are appended to `Output`.
///
/// `Format` is `jsonl` or `sqlite`; when omitted it follows the file
/// extension (`.db`, `.sqlite`, `.sqlite3` = SQLite, anything else = JSON Lines).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct CollectorConfig {
    pub name: String,
    pub patterns: Vec<String>,
    pub output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// SQLite table name (default `messages`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            connections: Vec::new(),
            time_key_variable: None,
            exclude_patterns: Vec::new(),
            maximum_row_height: None,
            max_records: DEFAULT_MAX_RECORDS,
            reply_timeout_ms: DEFAULT_REPLY_TIMEOUT_MS,
            request_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
            solclient_library: None,
            spool_enabled: true,
            spool_dir: None,
            spool_max_mb: DEFAULT_SPOOL_MAX_MB,
            spool_segment_mb: DEFAULT_SPOOL_SEGMENT_MB,
            hot_max_mb: DEFAULT_HOT_MAX_MB,
            collectors: Vec::new(),
            reconnect: ReconnectConfig::default(),
        }
    }
}

impl AppConfig {
    /// Parse from JSON text, accepting both the list and the legacy single-profile form.
    pub fn from_json(text: &str) -> Result<Self> {
        let mut cfg = Self::from_json_raw(text)?;
        cfg.normalize();
        Ok(cfg)
    }

    /// Parse without [`AppConfig::normalize`]: what the file literally says
    /// (used by the settings editor so saving does not copy inherited values
    /// into every profile).
    pub fn from_json_raw(text: &str) -> Result<Self> {
        // Strip a UTF-8 BOM: files written by Visual Studio often start with one.
        let text = text.trim_start_matches('\u{feff}');
        let value: serde_json::Value = serde_json::from_str(text).context("invalid JSON")?;
        let mut cfg: AppConfig = if value.get("ConnInfoList").is_some() {
            serde_json::from_value(value)?
        } else {
            let single: ConnectionInfo = serde_json::from_value(value.clone())?;
            let mut cfg: AppConfig = serde_json::from_value(value).unwrap_or_default();
            cfg.connections = vec![single];
            cfg
        };
        if cfg.max_records == 0 {
            cfg.max_records = DEFAULT_MAX_RECORDS;
        }
        Ok(cfg)
    }

    /// Normalized copy (see [`AppConfig::normalize`]).
    pub fn normalized(&self) -> Self {
        let mut c = self.clone();
        c.normalize();
        c
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Self::from_json(&text).with_context(|| format!("cannot parse {}", path.display()))
    }

    /// Like [`AppConfig::load`] without normalizing.
    pub fn load_raw(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Self::from_json_raw(&text).with_context(|| format!("cannot parse {}", path.display()))
    }

    /// Write as pretty JSON with the OS line ending.
    ///
    /// The file holds passwords: on Unix a new file is created owner-only
    /// (0600); an existing file keeps its permissions.
    pub fn save(&self, path: &Path) -> Result<()> {
        use std::io::Write;
        let mut text = crate::content::to_os_newlines(&serde_json::to_string_pretty(self)?).into_owned();
        text.push_str(crate::content::LINE_ENDING);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600);
        }
        open.open(path)
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .with_context(|| format!("cannot write {}", path.display()))
    }

    /// Fill derived values: unnamed profiles get `Noname-N`, and profiles
    /// inherit the global `TimeKeyVariable` / `ExcludePatterns`.
    pub fn normalize(&mut self) {
        if self.max_records == 0 {
            self.max_records = DEFAULT_MAX_RECORDS;
        }
        if self.spool_segment_mb == 0 {
            self.spool_segment_mb = DEFAULT_SPOOL_SEGMENT_MB;
        }
        self.spool_max_mb = self.spool_max_mb.max(self.spool_segment_mb);
        if self.hot_max_mb == 0 {
            self.hot_max_mb = DEFAULT_HOT_MAX_MB;
        }
        let mut seq = 1;
        for conn in &mut self.connections {
            if conn.alias.trim().is_empty() {
                conn.alias = format!("Noname-{seq}");
                seq += 1;
            }
            if conn.time_key_variable.as_deref().unwrap_or("").is_empty() {
                conn.time_key_variable = self.time_key_variable.clone();
            }
            if conn.exclude_patterns.as_ref().is_none_or(Vec::is_empty) {
                conn.exclude_patterns = Some(self.exclude_patterns.clone());
            }
            if conn.reconnect.is_none() {
                conn.reconnect = Some(self.reconnect);
            }
        }
    }

    /// Collector preset by name (case-insensitive).
    pub fn collector(&self, name: &str) -> Option<&CollectorConfig> {
        self.collectors.iter().find(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// Find a profile by alias (exact match first, then case-insensitive).
    pub fn find(&self, alias: &str) -> Option<&ConnectionInfo> {
        self.connections
            .iter()
            .find(|c| c.alias == alias)
            .or_else(|| self.connections.iter().find(|c| c.alias.eq_ignore_ascii_case(alias)))
    }

    /// Profile by alias, or the first profile when `alias` is `None`.
    pub fn select(&self, alias: Option<&str>) -> Result<&ConnectionInfo> {
        match alias {
            Some(a) => self
                .find(a)
                .with_context(|| format!("Alias [{a}] is not defined")),
            None => self
                .connections
                .first()
                .context("connection list is empty"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"{
      "ConnInfoList": [
        { "Alias": "Default", "HostName": "localhost", "VPNName": "default",
          "QueueName": "DEV/QUEUE", "UserName": "admin", "Password": "admin",
          "SEMPHostName": "http://127.0.0.1:8084", "ReplyQueueName": "REPLY/DEV/QUEUE" },
        { "HostName": "127.0.0.1", "VPNName": "default", "UserName": "admin" }
      ],
      "TimeKeyVariable": "TimeKey",
      "MaximumRowHeight": 50,
      "ExcludePatterns": ["\"TESTID\"", "def"]
    }"#;

    #[test]
    fn parses_list_and_inherits_globals() {
        let cfg = AppConfig::from_json(LIST).unwrap();
        assert_eq!(cfg.connections.len(), 2);
        assert_eq!(cfg.connections[1].alias, "Noname-1");
        assert_eq!(cfg.connections[1].time_key_variable.as_deref(), Some("TimeKey"));
        assert_eq!(cfg.connections[1].exclude_patterns().len(), 2);
        assert_eq!(cfg.max_records, DEFAULT_MAX_RECORDS);
        assert_eq!(cfg.select(Some("default")).unwrap().host_name, "localhost");
        assert!(cfg.select(Some("missing")).is_err());
    }

    #[test]
    fn parses_legacy_single_profile_with_bom() {
        let text = "\u{feff}{\"HostName\":\"h\",\"VPNName\":\"v\",\"UserName\":\"u\",\"TimeKeyVariable\":\"TK\"}";
        let cfg = AppConfig::from_json(text).unwrap();
        assert_eq!(cfg.connections.len(), 1);
        assert_eq!(cfg.connections[0].time_key_variable.as_deref(), Some("TK"));
    }

    #[test]
    fn raw_load_keeps_inheritance_out_of_profiles() {
        let raw = AppConfig::from_json_raw(LIST).unwrap();
        assert_eq!(raw.connections[1].alias, "", "raw keeps the empty alias");
        assert!(raw.connections[1].time_key_variable.is_none());
        let json = serde_json::to_string(&raw).unwrap();
        assert!(!json.contains("Noname"), "saving raw does not write derived values");
        assert_eq!(raw.normalized(), AppConfig::from_json(LIST).unwrap());
    }

    #[test]
    fn debug_output_hides_the_password() {
        let info = ConnectionInfo { user_name: "admin".into(), password: "s3cret-pw".into(), ..Default::default() };
        let text = format!("{info:?} {info:#?}");
        assert!(!text.contains("s3cret-pw"), "{text}");
        assert!(text.contains("admin") && text.contains("***"));
    }

    #[cfg(unix)]
    #[test]
    fn save_creates_an_owner_only_file() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("cfg-perm-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        AppConfig::from_json(LIST).unwrap().save(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let _ = std::fs::remove_file(&path);
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn save_uses_os_line_endings() {
        let path = std::env::temp_dir().join(format!("cfg-eol-{}.json", std::process::id()));
        AppConfig::from_json(LIST).unwrap().save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(text.ends_with(crate::content::LINE_ENDING));
        if cfg!(windows) {
            assert_eq!(text.matches('\n').count(), text.matches("\r\n").count(), "every line ends with CRLF");
        } else {
            assert!(!text.contains('\r'));
        }
    }

    #[test]
    fn parses_collectors() {
        let cfg = AppConfig::from_json(
            r#"{"ConnInfoList":[{"HostName":"h"}],
                "Collectors":[{"Name":"orders","Patterns":["\"type\":\\s*\"ORDER\""],"Output":"o.db","Table":"orders"}]}"#,
        )
        .unwrap();
        let c = cfg.collector("ORDERS").unwrap();
        assert_eq!(c.patterns, vec!["\"type\":\\s*\"ORDER\""]);
        assert_eq!((c.output.as_str(), c.table.as_deref()), ("o.db", Some("orders")));
        assert!(cfg.collector("missing").is_none());
    }

    #[test]
    fn global_exclude_patterns_absent_does_not_panic() {
        let cfg = AppConfig::from_json(r#"{"ConnInfoList":[{"HostName":"h"}]}"#).unwrap();
        assert!(cfg.connections[0].exclude_patterns().is_empty());
    }
    #[test]
    fn host_lists_and_reconnect_settings() {
        let cfg = AppConfig::from_json(
            r#"{"ConnInfoList":[
                {"Alias":"HA","HostName":"tcp://a:55555, tcp://b:55555;tcp://c:55555","VPNName":"v","UserName":"u",
                 "Reconnect":{"ReconnectRetries":-1,"ReconnectRetryWaitMs":1000}},
                {"Alias":"One","HostName":"tcp://a:55555","VPNName":"v","UserName":"u"}],
              "Reconnect":{"ConnectRetries":2,"ConnectTimeoutMs":5000}}"#,
        )
        .unwrap();
        let ha = cfg.find("HA").unwrap();
        assert_eq!(ha.hosts().unwrap(), ["tcp://a:55555", "tcp://b:55555", "tcp://c:55555"]);
        assert_eq!(ha.session_host().unwrap(), "tcp://a:55555,tcp://b:55555,tcp://c:55555");
        // Profile override: unspecified keys take the built-in defaults.
        let r = ha.reconnect_settings();
        assert_eq!((r.reconnect_retries, r.reconnect_retry_wait_ms, r.connect_retries), (-1, 1000, 0));
        // Without an override the profile inherits the global settings.
        let r = cfg.find("One").unwrap().reconnect_settings();
        assert_eq!((r.connect_retries, r.connect_timeout_ms, r.reconnect_retries), (2, 5000, 3));
        assert!(ha.validate().is_ok());

        let many = ConnectionInfo {
            host_name: (0..8).map(|i| format!("tcp://h{i}:55555")).collect::<Vec<_>>().join(","),
            vpn_name: "v".into(),
            user_name: "u".into(),
            ..Default::default()
        };
        assert!(format!("{:#}", many.validate().unwrap_err()).contains("more than 7"));
        // IPv4 octet patterns: 6 hosts, narrowest range first.
        let pattern = ConnectionInfo { host_name: "tcp://127.0.0,1.1-3:55555".into(), ..many.clone() };
        assert_eq!(
            pattern.session_host().unwrap(),
            "tcp://127.0.0.1:55555,tcp://127.0.0.2:55555,tcp://127.0.0.3:55555,\
             tcp://127.0.1.1:55555,tcp://127.0.1.2:55555,tcp://127.0.1.3:55555"
        );
        let too_wide = ConnectionInfo { host_name: "10.0.0,1.1-4".into(), ..many.clone() };
        assert!(too_wide.validate().is_err(), "8 hosts > 7");
        let semp = ConnectionInfo { semp_host_name: "http://10.0.0.1-2:8080".into(), ..many };
        assert_eq!(semp.semp_hosts().unwrap(), ["http://10.0.0.1:8080", "http://10.0.0.2:8080"]);
        let bad = ReconnectConfig { reconnect_retries: -2, ..Default::default() };
        assert!(bad.validate().is_err());
        // Defaults are not written back to the file.
        let text = serde_json::to_string(&AppConfig::default()).unwrap();
        assert!(!text.contains("Reconnect"), "{text}");
    }
}
