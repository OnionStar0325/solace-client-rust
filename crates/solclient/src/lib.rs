//! Safe, minimal wrapper over the Solace C API.
//!
//! Ownership chain (drop order is enforced by `Arc`s):
//! `Flow` -> `Session` -> `Context` -> `SolClient` (library + function table).
//!
//! Callbacks run on the context thread. They are wrapped in `catch_unwind`
//! so a panic never unwinds into C code.

mod error;
pub mod ffi;
mod loader;
mod message;
mod props;
mod session;

pub use error::{Result, SolError};
pub use loader::{default_library_names, SolClient};
pub use message::{DestinationKind, MessageView, OutMessage, OwnedMessage, Payload};
pub use session::{
    AckMode, Context, Flow, FlowEvent, FlowOptions, Session, SessionEvent, SessionOptions,
};
