//! Process scheduling for native DREAM processes and the optional BEAM engine.
//!
//! The `native-processes` feature provides the process kernel: identities,
//! mailboxes, links, monitors, native hosts, timers, and local routing. The
//! additive `beam` feature provides bytecode execution and the BEAM runtime
//! services. The existing BEAM scheduler and `ProcessKernel` currently share
//! the lower-level process types but have not yet completed their common-owner
//! extraction; the design backlog tracks that convergence.

#![cfg_attr(
    not(any(feature = "unsafe-jit", feature = "unsafe-arena")),
    deny(unsafe_code)
)]

#[cfg(not(any(feature = "native-processes", feature = "beam")))]
compile_error!("enable either the `native-processes` feature or the additive `beam` feature");

mod process_kernel;
mod spawn_child;

pub use process_kernel::{NATIVE_SCHEDULER_STACK_SIZE, ProcessKernel};
pub use spawn_child::{
    ChildSpawnError, SpawnChildFactory, SpawnChildLease, SpawnChildRequest, SpawnChildResult,
};

#[cfg(feature = "beam")]
include!("beam.rs");

#[cfg(not(feature = "beam"))]
pub use process_kernel::{RunResult, Scheduler, fiber};
