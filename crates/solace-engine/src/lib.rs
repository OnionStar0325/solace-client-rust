//! Messaging engine shared by GUI and CLI.
//!
//! * [`backend`] – broker access behind the [`backend::Connector`] /
//!   [`backend::Connection`] traits (real `solclient` or in-memory `mock`).
//! * [`session`] – one actor per connection (GUI tab): control thread,
//!   sender thread and message-processing thread, all fed by bounded channels.
//! * [`model`] – plain data passed between them.

pub mod backend;
pub mod collect;
pub mod model;
pub mod pipeline;
pub mod session;
pub mod spool;
pub mod topic;

pub use backend::{create_connector, BackendKind, Connection, Connector, FlowHandle};
pub use model::*;
pub use session::{BatchHandle, Notify, SessionConfig, SessionEvent, SessionHandle, SpoolRow};
pub use solace_semp::QueueInfo;
pub use collect::{CollectFormat, CollectInfo, CollectStats};
pub use topic::Subscription;
