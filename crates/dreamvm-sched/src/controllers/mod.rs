//! OTP-service controllers subsystem.
//!
//! Groups the state that belongs to OTP services rather than the run loop:
//! the embedded `.beam` boot fixtures, their parse caches, and the preload
//! function that seeds every new `Scheduler` with those fixtures.
//!
//! Subsequent phases will add:
//! - `application`: `ApplicationController` (Phase 4)
//! - `boot_executor`: `BootExecutor` (Phase 4)
//!
//! See `docs/design/sched-decomposition.md` Phase 2.

pub mod fixtures;
