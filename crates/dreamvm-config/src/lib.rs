//! `dreamvm-config`: DREAM's configuration surface.
//!
//! ## What this crate is
//!
//! Two concerns that share precedence machinery and CLI wiring: VM
//! configuration (`dream.toml` -> `VmConfig`, layered with CLI flags
//! and environment) and the OTP application environment (the
//! `application:get_env/set_env/...` BIFs over the table owned by
//! `dreamvm-application`, plus `sys.config`/`.app`/`vm.args` ingestion
//! via `erly-config`). `dream.toml` configures the VM; `sys.config`
//! configures the applications running on it.
//!
//! Stub crate: the scope contract is `docs/crates/dreamvm-config.md`;
//! the implementation lands in v0.5 chunk B2.
