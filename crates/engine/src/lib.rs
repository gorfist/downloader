//! Segmented, resumable download engine.
//!
//! The engine has no UI dependencies: the desktop app, the `dl-cli` tool and
//! the integration tests all drive it through [`Engine`].

mod checksum;
mod cookies;
mod download;
mod engine;
mod error;
pub mod filename;
mod http;
mod limits;
mod markers;
mod media;
mod queue;
mod secrets;
mod store;
mod transfer;

pub use engine::{Engine, EngineConfig};
pub use error::{EngineError, Result};
pub use secrets::{MemorySecrets, SecretStore, is_secret_header};
pub use shared;
pub use media::MediaTools;
pub use transfer::Tuning;
