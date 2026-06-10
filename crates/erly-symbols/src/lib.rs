//! Cross-cutting BEAM identity types for the erly toolbox.
//!
//! See `docs/crates/erly-symbols.md` for scope, performance
//! budget, test strategy, and the open questions whose
//! resolution will be reflected in the type bodies below.
//!
//! This crate is layer 1 per ADR 0001 and depends only on `std`
//! (ADR 0001 / ADR 0002 foundation constraint). It defines, once,
//! the identity types that flow through every other crate in the
//! workspace per ADR 0004.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod atom;
mod atom_quoting;
mod error;
mod function_ref;
mod mfa;
mod module_ref;
mod monitor_target;
mod node_name;
mod pid;
mod port;
mod reference;
mod type_ref;

pub use atom::{Atom, AtomError};
pub use atom_quoting::{
    is_bare_atom_name, is_reserved_word, parse_atom_name, push_atom_name, write_atom_name,
};
pub use error::ConstructionError;
pub use function_ref::FunctionRef;
pub use mfa::{Mfa, MfaParseError};
pub use module_ref::{
    ModuleParts, ModuleRef, elixir_module_to_erlang_atom, erlang_atom_to_elixir_module,
    erlang_atom_to_gleam_module, gleam_module_to_erlang_atom,
};
pub use monitor_target::MonitorTarget;
pub use node_name::{NodeName, NodeNameError};
pub use pid::{Pid, PidParseError};
pub use port::{Port, PortParseError};
pub use reference::{REF_MAX_IDS, Ref, RefParseError};
pub use type_ref::TypeRef;
