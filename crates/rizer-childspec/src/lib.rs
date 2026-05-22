//! Static extractor of supervisor child specs from Core Erlang modules.
//!
//! Given a `rizer_core_erlang::Module`, this crate finds `init/1` and
//! surfaces each child's `{id, start MFA, restart, shutdown, type, modules}`
//! as typed values. Map-form (`#{}`) and legacy 6-tuple child specs are
//! both supported.
//!
//! See `docs/crates/rizer-childspec.md` for scope, design rationale,
//! oracle-inheritance claim (ADR 0010), and out-of-scope classification.
//!
//! Layer 5 per ADR 0001. Sans-io per ADR 0002. No `unsafe`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod extract;
mod types;

pub use extract::extract_child_specs;
pub use types::{
    ChildSpec, ChildType, Completeness, Modules, Resolved, RestartType, Shutdown, StartMfa,
    SupervisorChildSpecs,
};
