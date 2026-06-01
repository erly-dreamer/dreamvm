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
//! ## Design: controller as a registered process, body in Rust
//!
//! OTP splits this across `application_controller` (a `gen_server`
//! registered as the atom `application_controller`), `application_master`
//! (a per-app process pair that links the app's top supervisor to the
//! controller and applies the start-type exit policy), and the
//! `application` API module (a thin shim that delegates every call to
//! `application_controller:*`). See
//! `~/github/erlang/otp/lib/kernel/src/application.erl`,
//! `application_controller.erl`, `application_master.erl`.
//!
//! DREAM keeps the same *shape* -- a registered `application_controller`
//! process and a per-app master that owns the start-type policy -- but
//! implements the controller body in Rust rather than running OTP's
//! `application_controller.beam` `gen_server` loop. The reason mirrors
//! the `dreamvm-logging` choice (B3): OTP's controller is a `gen_server`
//! plus a private ETS table (`ac_tab`) plus an async master-spawn dance
//! (`spawn_starter` -> `gen_server:cast({application_started,...})`) whose
//! entire observable job is "load the `.app` keys, run the callback
//! `Mod:start/2`, register the result, and watch the top supervisor".
//! DREAM already owns the process table, the ETS registry, and the
//! interpreter that runs `Mod:start/2`; running OTP's controller loop on
//! top would duplicate that machinery and demand a live `gen_server`
//! process just to reach the same observable behaviour.
//!
//! The interception boundary is the **`application_controller:*` exported
//! functions** (`load_application/1`, `start_application/2`,
//! `stop_application/1`, `which_applications/0`, `loaded_applications/0`,
//! `is_running/1`, `get_env/2,3`, `set_env/3,4`, `unset_env/2`,
//! `get_all_env/1`, `get_key/2`). OTP's `application.beam` shim
//! (committed as a fixture) runs unchanged and routes into this Rust
//! controller. The `application_controller:get_env/2,3` clauses are pure
//! `ets:lookup_element(ac_tab, ...)` reads in OTP, so the `ac_tab` env
//! table this crate owns uses the **same `{{env, App, Key}, Val}` object
//! shape** OTP uses -- both the Rust accessor (`get_env`) and any code
//! reading `ac_tab` through the `ets:*` BIFs observe the same store.
//!
//! ## Env-table ownership (the accessor `dreamvm-config` / B2 uses)
//!
//! [`ApplicationController`] owns the `ac_tab` env table. It is created
//! once at controller construction ([`ApplicationController::ensure_ac_tab`]),
//! seeded from a `.app`'s `env` key on [`ApplicationController::load`], and
//! mutated by [`ApplicationController::set_env`] /
//! [`ApplicationController::unset_env`]. B2 (`dreamvm-config`) provides the
//! user-facing `application:get_env/set_env/...` BIFs; it calls
//! [`ApplicationController::get_env`] / [`ApplicationController::set_env`]
//! (the Rust API here) which read and write `ac_tab`. B1 owns the table's
//! lifecycle; B2 owns the BIF surface over it.
//!
//! ## Layer / dependencies
//!
//! Layer 7. Depends on `dreamvm-term` (4), `dreamvm-error` (5),
//! `dreamvm-process` (6), `dreamvm-atom-table` (5), and `dreamvm-ets` (7,
//! same-layer DAG -- the env table lives in the shared `EtsRegistry`).
//! It deliberately does **not** depend on `dreamvm-interp` or
//! `dreamvm-sched`: the controller is a pure state machine over the
//! process table + ETS registry, exactly as `dreamvm-ets` is. The
//! interpreter (which depends on this crate) drives the `Mod:start/2`
//! re-entry; the scheduler owns the controller instance and threads it
//! into the per-slot context. This keeps the dependency edge one-way and
//! avoids the cycle that would arise if the controller called back into
//! the interpreter directly.
//!
//! ## Scope doc
//!
//! `docs/crates/dreamvm-application.md`.

#![forbid(unsafe_code)]

mod controller;

pub use controller::{
    AppCallback, AppKeys, ApplicationController, ControllerError, MaxLimit, StartOutcome,
    StartType, StartedApp,
};

/// DREAM-shipped boot-script driver (`dreamvm_boot_driver.beam`), embedded at
/// compile time so the runtime can drive a parsed `.boot` script as Erlang
/// code on a stable long-lived process -- mirrors the role OTP
/// `init.erl::do_boot/2` plays. Pre-registered by `Scheduler::new` alongside
/// the application-master fixture; see
/// `crates/dreamvm-application/sources/dreamvm_boot_driver.erl` for the
/// `run/1` protocol the Rust executor speaks.
pub const BOOT_DRIVER_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_boot_driver.beam");

/// DREAM-shipped application-master boot protocol (`dreamvm_app_master.beam`),
/// embedded at compile time so any caller that initialises an application
/// controller can pre-register the module without disk / fixture-crate
/// coupling.
///
/// `application_controller:start_application/2`'s intercept redirects callback
/// applications into `dreamvm_app_master:boot/4` (mirrors OTP
/// `application_master:start_link/2`). The master is DREAM-authored
/// production code, not a test fixture; its `.erl` source lives at
/// `crates/dreamvm-application/fixtures/dreamvm_app_master.erl` and the
/// compiled `.beam` (regenerated via `cargo xtask gen-fixtures`) ships
/// alongside it. `dreamvm-sched` consumes this constant in `Scheduler::new`
/// to lower + register the module before any boot-script directive runs, so
/// the start-application redirect always resolves regardless of which code
/// path the operator configured.
pub const APP_MASTER_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_app_master.beam");
