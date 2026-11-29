//! The shapes shprd's HTTP and WebSocket API speaks, with no server in them.
//!
//! The service (`shprd-server`), the web app's generated TypeScript and the
//! coming terminal UI all read the same types, so they live here, free of
//! axum and of anything that runs a service.

pub mod dto;

pub use dto::exports;
