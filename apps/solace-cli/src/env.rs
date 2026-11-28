//! Configuration + backend resolution shared by all commands.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use solace_core::{paths, AppConfig, ConnectionInfo};
use solace_engine::{create_connector, BackendKind, Connection, Connector};

use crate::args::GlobalArgs;

pub struct Env {
    pub config: AppConfig,
    pub connector: Arc<dyn Connector>,
}

impl Env {
    pub fn load(global: &GlobalArgs) -> Result<Self> {
        let config = match paths::resolve(global.config.as_deref(), paths::CONNECTION_FILE) {
            Some(path) => {
                tracing::info!(path = %path.display(), "configuration");
                AppConfig::load(&path)?
            }
            None if global.mock => mock_config(),
            None => anyhow::bail!(
                "{} not found (use --config, or place it in the working directory, next to the executable, or in {})",
                paths::CONNECTION_FILE,
                paths::user_config_dir().map(|p| p.display().to_string()).unwrap_or_default()
            ),
        };
        let kind = if global.mock { BackendKind::Mock } else { BackendKind::Solclient };
        let lib = global.lib.clone().or_else(|| config.solclient_library.as_ref().map(PathBuf::from));
        Ok(Self { connector: create_connector(kind, lib), config })
    }

    pub fn profile(&self, alias: Option<&str>) -> Result<ConnectionInfo> {
        Ok(self.config.select(alias)?.clone())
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
