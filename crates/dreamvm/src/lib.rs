#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! Low-level embeddable BEAM virtual machine over the `dreamvm-core-*` runtime.
//!
//! [`Vm`] (aliased from [`CoreVm`]) pairs a multi-scheduler actor cluster
//! (`dreamvm-core-exec` and `dreamvm-core-actor`) with the two-generation
//! [`dreamvm_core_code::CodeServer`], lazy `.beam` autoloading from
//! [`CodePath`] (including embedded OTP and Elixir archives), kernel I/O
//! servers (`user`, `standard_error`, `init`, `user_drv`), ETS, file, socket,
//! and port hosts, and optional tiered native execution via [`CoreJitBackend`].
//!
//! # Quick start
//!
//! ```no_run
//! use dreamvm::{CoreExecOutcome, Vm};
//! use erly_etf::Term;
//!
//! # fn run(factorial_beam: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
//! let mut vm = Vm::new();
//! vm.load_bytes(factorial_beam, "factorial")?;
//! let out = vm.run_scheduled_etf("factorial", "fact", &[Term::SmallInteger(5)])?;
//! assert_eq!(out, CoreExecOutcome::Value(Term::SmallInteger(120)));
//! # Ok(())
//! # }
//! ```
//!
//! # Related crates
//!
//! - `dreamvm-native` provides the application-facing Rust SDK (`Vm`, `Node`,
//!   typed `GenServer` services, codecs, and resource handles).
//! - `dreamvm-cli` drives the command-line executable (`dreamvm run`, `erl`,
//!   `elixir`, `mix`, `iex`, `daemon`, `build`, `doctor`).
//! - `dreamvm-core-{word,heap,bif,code,actor,exec,jit}` own the underlying word
//!   representation, generational heaps, BIF dispatch, bytecode loader, actor
//!   table, multi-scheduler pool, and Cranelift native JIT.

/// Core virtual machine implementation and runtime subsystem wiring.
pub mod core_vm;
/// Multi-tenant sandboxed `CoreVm` isolates, quotas, fuel budgets, and `VirtualIoRealm`.
pub mod isolate;
/// Build-time `.rodata` heap and code snapshots (`PrevalidatedBootImage` & `CoreVm::from_snapshot`).
pub mod snapshot;

pub use core_vm::*;
pub use dreamvm_core_code::CodePath;
#[cfg(feature = "aot")]
use dreamvm_core_jit as _;
pub use isolate::*;
pub use snapshot::*;

/// Primary embeddable BEAM virtual machine type.
pub type Vm = CoreVm;
/// Primary runtime configuration for [`Vm`].
pub type VmConfig = CoreVmConfig;
/// Primary error type returned by [`Vm`] operations.
pub type VmError = CoreVmError;
/// Primary execution outcome returned by [`Vm::run_scheduled_etf`].
pub type VmExecOutcome = CoreExecOutcome;
/// Portable value type returned inside [`CoreExecOutcome::Value`].
pub type VmRunValue = erly_etf::Term;
