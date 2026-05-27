//! `dreamvm-rust-process`: Rust-as-BEAM-process host.
//!
//! ## What this crate is
//!
//! Lets a Rust struct act as a first-class BEAM process: the struct
//! implements a trait that receives messages from the scheduler mailbox,
//! sends messages to other processes, and participates in supervision
//! trees exactly like a BEAM process.
//!
//! This is the first real consumer of `dreamvm-resources` at v0.4
//! (post-mortem item #9): a Rust process wraps its state in a
//! `Resource<T>` so the GC can track its lifetime and fire the drop
//! hook when the process exits.
//!
//! Rust processes enable v0.4 integration tests that need a native
//! Rust component interacting with the BEAM actor model without
//! spawning a separate OS thread or green task.
//!
//! ## Status (v0.4)
//!
//! Stub. Implementation lands in chunk B2, after P1 (`Repr::Resource`
//! extension) is available. This crate exists to register the workspace
//! member and layer assignment ahead of the implementation burst.
//!
//! ## Layer
//!
//! Layer 7. Depends on `dreamvm-term` (layer 4) and will depend on
//! `dreamvm-resources` (layer 5) and `dreamvm-process` (layer 6)
//! when B2 lands. Does not depend on anything above layer 7.
//!
//! ## Runtime stance
//!
//! Async-capable: Rust processes receive messages asynchronously.
//! Depends on `tokio` indirectly via `dreamvm-sched`. Per ADR 0002,
//! the sans-io boundary is at the trait interface; the Rust process
//! body is free to perform I/O.

#[doc(hidden)]
pub fn stub_marker() {}
