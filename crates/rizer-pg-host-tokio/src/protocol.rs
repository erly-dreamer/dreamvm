//! Protocol constants and notes for the OTP `pg` scope protocol.
//!
//! See `crates/rizer-pg-host-blocking/src/protocol.rs` for the full
//! description of the OTP 23-28 and OTP 29+ wire shapes.
//!
//! This module is the tokio-sibling equivalent; the peer-broadcast
//! path is equally deferred here. The engineering reasons are identical to
//! those documented in the blocking crate's scope doc.
