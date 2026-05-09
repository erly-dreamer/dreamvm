//! `rizer-explorer` library surface.
//!
//! Exposes `cli::run` so integration tests can drive the CLI in-process
//! without spawning a subprocess. This is intentionally minimal; the library
//! is a test-harness convenience, not a public API.
//!
//! See `docs/crates/rizer-explorer.md` for scope, performance budget, and
//! open questions.
//!
//! Layer 9 per `crates/xtask/src/main.rs::layer_map`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod cli;

pub mod args;
mod connect;
mod error;
mod nodes;
mod parse;
pub mod render;

mod app;
mod ets;
mod process;
mod system;

pub mod testing;
