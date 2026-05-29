//! `dreamvm-application`: DREAM's OTP `application_controller`.
//!
//! ## What this crate is
//!
//! The registered process and boot path that start OTP applications:
//! `application:start/1` plus the `load`/`stop`/`ensure_all_started`
//! surface needed to bring a Phoenix release up, supervision of each
//! started application through an application master, and ownership of
//! the application-environment table that `dreamvm-config`'s env BIFs
//! read and write.
//!
//! Stub crate: the scope contract is `docs/crates/dreamvm-application.md`;
//! the implementation lands in v0.5 chunk B1.
