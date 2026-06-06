//! OTP-service controllers subsystem.
//!
//! Groups the state that belongs to OTP services rather than the run loop:
//! the `ApplicationController`, the `BootExecutor`, the embedded `.beam`
//! boot fixtures, their parse caches, and the preload function that seeds
//! every new `Scheduler` with those fixtures.
//!
//! `ControllerSet` bundles the OTP-service state so `Scheduler` holds
//! `controllers: ControllerSet` rather than individual fields.
//!
//! See `docs/design/sched-decomposition.md` Phase 4.

pub mod application;
pub mod boot_executor;
pub mod fixtures;

use crate::controllers::application::ApplicationController;

/// OTP-service state bundled together out of the `Scheduler` god-object.
///
/// At Phase 4 this holds the `ApplicationController`; subsequent phases
/// may add further controller-shaped state (e.g. boot-mode coordinator).
/// The `BootExecutor` holds a borrow of `Scheduler` for the duration of a
/// single boot run and is not stored here.
///
/// See `docs/design/sched-decomposition.md` Phase 4.
pub struct ControllerSet {
    /// Rust-side application-controller state (ADR 0012 stripped version).
    ///
    /// Owns the pre-boot `ac_tab` env table and tracks started applications
    /// for the Rust-side start-type exit policy. The placeholder pid is
    /// registered as `application_controller` so pre-boot `gen_server:call`s
    /// from OTP code reach it.
    pub ac: ApplicationController,
}

impl ControllerSet {
    /// Construct a `ControllerSet` from the parts built in `Scheduler::build`.
    pub fn new(ac: ApplicationController) -> Self {
        Self { ac }
    }
}
