//! `dreamvm-logging`: DREAM's structured-logging backend.
//!
//! ## What this crate is
//!
//! Replaces the no-op `:logger`/`error_logger` stubs with a working
//! `:logger` handler chain that bridges OTP log events to the host's
//! `tracing` ecosystem, keeps a bounded in-memory ring buffer of recent
//! events, and wires the `error_logger`/SASL report path that OTP
//! behaviours emit on crash. The CBOR crashdump writer is a later v0.5
//! chunk (Z2), not scoped here.
//!
//! Stub crate: the scope contract is `docs/crates/dreamvm-logging.md`;
//! the implementation lands in v0.5 chunk B3.
