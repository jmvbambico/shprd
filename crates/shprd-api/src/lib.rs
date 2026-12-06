//! The shapes shprd's HTTP and WebSocket API speaks, with no server in them.
//!
//! The service (`shprd-server`), the web app's generated TypeScript and the
//! coming terminal UI all read the same types, so they live here, free of
//! axum and of anything that runs a service.

pub mod dto;
pub mod version_parse;

/// The version shprd reports everywhere (`--version`, `/api/health`, the
/// status row, the TUI's older-client check): the release tag without its `v`,
/// `<tag>+<n>.g<sha>` between tags, `SHPRD_VERSION` when set, else `0.0.0-dev`.
pub const VERSION: &str = include_str!(concat!(env!("OUT_DIR"), "/version.txt"));

#[cfg(feature = "export-ts")]
pub use dto::exports;
