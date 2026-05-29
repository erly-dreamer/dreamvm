//! `dreamvm-host-runtime`: supervised erly host-task adapter.
//!
//! ## What this crate is
//!
//! Runs `erly-pg-host-tokio`'s host-side pg scope server as a tokio
//! task supervised by a `dreamvm-rust-process`, so the host's lifecycle
//! (start, link, monitor, shutdown, restart) is tied to a DREAM process
//! like any other supervised child. This is the seam between the async
//! erly host task and DREAM's synchronous process/scheduler world (pg
//! integration Option A).
//!
//! Stub crate: the scope contract is `docs/crates/dreamvm-host-runtime.md`;
//! the implementation lands in v0.5 chunk C6.
