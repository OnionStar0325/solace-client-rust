//! Configuration + backend resolution shared by all commands.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use solace_core::{paths, AppConfig, ConnectionInfo};
use solace_engine::{create_connector, BackendKind, Connection, Connector};

use crate::args::{ConnArgs, GlobalArgs};

pub struct Env {
    pub config: AppConfig,
    pub connector: Arc<dyn Connector>,
    overrides: ConnArgs,
}

impl Env {
    pub fn load(global: &GlobalArgs) -> Result<Self> {
        let mut overrides = global.conn.clone();
        if overrides.password_stdin {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).context("cannot read the password from stdin")?;
            overrides.password = Some(line.trim_end_matches(['\r', '\n']).to_string());
        }
        let config = match paths::resolve(global.config.as_deref(), paths::CONNECTION_FILE) {
            Some(path) => {
                tracing::info!(path = %path.display(), "configuration");
                if global.config.is_none() && paths::from_work_dir(&path) {
                    tracing::warn!(
                    path = %path.display(),
                    "connectioninfo.json is read from the working folder; make sure you trust this folder \
                     (it can name the solClient library to load)"
                );
                }
                AppConfig::load(&path)?
            }
            None if global.mock => mock_config(),
            // Everything on the command line: no file needed.
            None if overrides.host.is_some() => {
                let mut cfg = AppConfig {
                    connections: vec![ConnectionInfo {
                        alias: "cli".into(),
                        vpn_name: "default".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                cfg.normalize();
                cfg
            }
            None => anyhow::bail!(
                "{} not found (use --config, or place it in the working directory, next to the executable, or in {})",
                paths::CONNECTION_FILE,
                paths::user_config_dir().map(|p| p.display().to_string()).unwrap_or_default()
            ),
        };
        let kind = if global.mock { BackendKind::Mock } else { BackendKind::Solclient };
        let lib = global.lib.clone().or_else(|| config.solclient_library.as_ref().map(PathBuf::from));
        Ok(Self { connector: create_connector(kind, lib), config, overrides })
    }

    /// Profile by alias (or the first one) with command-line connection
    /// options applied on top.
    pub fn profile(&self, alias: Option<&str>) -> Result<ConnectionInfo> {
        let mut info = self.config.select(alias)?.clone();
        apply(&mut info, &self.overrides);
        Ok(info)
    }

    pub fn connect(&self, info: &ConnectionInfo) -> Result<Arc<dyn Connection>> {
        self.connector
            .connect(info, Arc::new(|s| tracing::info!(state = ?s, "session")))
            .with_context(|| format!("cannot connect [{}]", info.display_name()))
    }
}

/// Built-in profile so `--mock` works without any file.
fn mock_config() -> AppConfig {
    let mut cfg = AppConfig {
        connections: vec![ConnectionInfo {
            alias: "Mock".into(),
            host_name: "mock".into(),
            vpn_name: "default".into(),
            queue_name: "DEV/QUEUE".into(),
            user_name: "admin".into(),
            reply_queue_name: "REPLY/DEV/QUEUE".into(),
            ..Default::default()
        }],
        time_key_variable: Some("TimeKey".into()),
        exclude_patterns: vec!["\"TESTID\"".into()],
        ..Default::default()
    };
    cfg.normalize();
    cfg
}

fn apply(info: &mut ConnectionInfo, o: &ConnArgs) {
    if let Some(v) = &o.host {
        info.host_name = v.clone();
    }
    if let Some(v) = &o.vpn {
        info.vpn_name = v.clone();
    }
    if let Some(v) = &o.user {
        info.user_name = v.clone();
    }
    if let Some(v) = &o.password {
        info.password = v.clone();
    }
    if let Some(v) = &o.semp_host {
        info.semp_host_name = v.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_replace_only_given_fields() {
        let mut info = ConnectionInfo {
            host_name: "tcp://file:55555".into(),
            vpn_name: "fv".into(),
            user_name: "fu".into(),
            password: "fp".into(),
            semp_host_name: "http://file:8080".into(),
            ..Default::default()
        };
        let o = ConnArgs { host: Some("tcp://cli:55555".into()), password: Some("cp".into()), ..Default::default() };
        apply(&mut info, &o);
        assert_eq!(info.host_name, "tcp://cli:55555");
        assert_eq!(info.password, "cp");
        assert_eq!((info.vpn_name.as_str(), info.user_name.as_str()), ("fv", "fu"));
        assert_eq!(info.semp_host_name, "http://file:8080");
    }
}
