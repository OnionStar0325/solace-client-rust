//! Domain logic shared by the GUI and the CLI.
//!
//! Nothing in this crate talks to the network or to the Solace C library, so
//! every module here is unit-testable on any OS.

pub mod alias;
pub mod config;
pub mod content;
pub mod filter;
pub mod history;
pub mod hosts;
pub mod paths;
pub mod template;

pub use alias::{AliasItem, AliasList};
pub use config::{AppConfig, CollectorConfig, ConnectionInfo, ReconnectConfig, MAX_HOSTS, MAX_SEMP_HOSTS};
pub use filter::{ExcludeFilter, NameFilter, SearchQuery};
pub use history::History;
