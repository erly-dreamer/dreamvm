//! Typed parser and structural validator for OTP `sys.config`,
//! `app.config`, and `vm.args` files.
//!
//! Two parser entry points: [`parse_sys_config`] (Erlang-term consult-style
//! config) and [`parse_vm_args`] (line-oriented BEAM startup flags).
//! Sans-io: bytes in, typed value out.
//!
//! See `docs/crates/rizer-config.md` for scope, format details, and
//! design rationale.
//!
//! Layer 3 per ADR 0001. Sans-io per ADR 0002. No `unsafe`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod sys_config;
mod vm_args;

pub use sys_config::{
    ResolveError, SysConfig, SysConfigEntry, SysConfigError, parse_sys_config, render_sys_config,
};
pub use vm_args::{VmArgs, VmArgsError, VmFlag, parse_vm_args};
