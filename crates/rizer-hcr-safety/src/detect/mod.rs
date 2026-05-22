//! Per-category finding-detection functions.
//!
//! Each sub-module is a small, focused predicate over already-typed input
//! values from the upstream crates. The orchestration in `crate::analyze`
//! wires them together and aggregates the verdict.

pub(crate) mod app_callback;
pub(crate) mod appup_diff;
pub(crate) mod attributes;
pub(crate) mod behaviour;
pub(crate) mod child_spec;
pub(crate) mod code_server;
pub(crate) mod export;
pub(crate) mod gen_server_state;
pub(crate) mod module_identity;
pub(crate) mod spec;
