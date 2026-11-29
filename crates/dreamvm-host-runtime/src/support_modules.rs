#![forbid(unsafe_code)]

//! BEAM support modules that every embedded VM running BEAM code loads.
//!
//! Each entry is a committed `.beam` built from `sources/` by
//! `cargo xtask gen-fixtures`. The CLI boots OTP's real `init` and loads
//! [`RUNNER_SUPPORT_MODULES`] on top of it.

/// The steps a fiber home runs as BEAM in its own process
/// (`sources/__dreamvm_host.erl`).
#[cfg(feature = "beam-core")]
pub(crate) const DREAMVM_HOST_BEAM: &[u8] = include_bytes!("../fixtures/__dreamvm_host.beam");

/// `dreamvm:*` node-wide diagnostics (`sources/dreamvm.erl`).
pub const DREAMVM_MODULE_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm.beam");

/// `dreamvm_native:spawn_link/2,3`, `get_state/1,2`, `inspect_state/1,2`, `info/0,1`, and `resource_info/0,1` (`sources/dreamvm_native.erl`).
pub const DREAMVM_NATIVE_MODULE_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_native.beam");

/// `dreamvm_debug:*` (`sources/dreamvm_debug.erl`).
pub const DREAMVM_DEBUG_MODULE_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_debug.beam");

/// `dreamvm_sim:*` (`sources/dreamvm_sim.erl`).
pub const DREAMVM_SIM_MODULE_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_sim.beam");

/// `dreamvm_grain:*` (`sources/dreamvm_grain.erl`).
pub const DREAMVM_GRAIN_MODULE_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_grain.beam");

/// The DREAM modules every VM the `dreamvm` command runs loads after OTP's boot
/// modules, as `(module, beam)` pairs: `__dreamvm_host` (which ends a Rust
/// service that stops as a `gen_server` does), `dreamvm`, `dreamvm_native`,
/// `dreamvm_debug`, and `dreamvm_sim`.
#[cfg(feature = "beam-core")]
pub const RUNNER_SUPPORT_MODULES: &[(&str, &[u8])] = &[
    ("__dreamvm_host", DREAMVM_HOST_BEAM),
    ("dreamvm", DREAMVM_MODULE_BEAM),
    ("dreamvm_native", DREAMVM_NATIVE_MODULE_BEAM),
    ("dreamvm_debug", DREAMVM_DEBUG_MODULE_BEAM),
    ("dreamvm_sim", DREAMVM_SIM_MODULE_BEAM),
];

/// `DreamVM.Grain` (`sources/dreamvm_grain_elixir.ex`).
pub const ELIXIR_DREAMVM_GRAIN_BEAM: &[u8] =
    include_bytes!("../fixtures/Elixir.DreamVM.Grain.beam");

/// The public Elixir names `DreamVM`, `DreamVM.Native`, `DreamVM.Sim`, and
/// `DreamVM.Debug` (`sources/dreamvm_elixir.ex`), and `DreamVM.Grain` with
/// the `dreamvm_grain` module it calls, as `(module, beam)` pairs, so Elixir
/// code finds them whichever Elixir runs.
#[cfg(feature = "beam-core")]
pub const ELIXIR_SUPPORT_MODULES: &[(&str, &[u8])] = &[
    ("dreamvm_grain", DREAMVM_GRAIN_MODULE_BEAM),
    ("Elixir.DreamVM.Grain", ELIXIR_DREAMVM_GRAIN_BEAM),
    (
        "Elixir.DreamVM",
        include_bytes!("../fixtures/Elixir.DreamVM.beam"),
    ),
    (
        "Elixir.DreamVM.Native",
        include_bytes!("../fixtures/Elixir.DreamVM.Native.beam"),
    ),
    (
        "Elixir.DreamVM.Sim",
        include_bytes!("../fixtures/Elixir.DreamVM.Sim.beam"),
    ),
    (
        "Elixir.DreamVM.Debug",
        include_bytes!("../fixtures/Elixir.DreamVM.Debug.beam"),
    ),
];

/// The embedded `init` surrogate (`sources/dreamvm_host_init.erl`).
#[cfg(feature = "beam-core")]
pub(crate) const DREAMVM_HOST_INIT_BEAM: &[u8] =
    include_bytes!("../fixtures/dreamvm_host_init.beam");

/// The boot-script driver the `init` surrogate runs (`sources/dreamvm_boot_driver.erl`).
#[cfg(feature = "beam-core")]
pub(crate) const DREAMVM_BOOT_DRIVER_BEAM: &[u8] =
    include_bytes!("../fixtures/dreamvm_boot_driver.beam");

/// Support modules loaded into each embedded VM, after the core host modules.
#[cfg(feature = "beam-core")]
pub(crate) const SUPPORT_MODULES: &[&[u8]] = &[
    DREAMVM_MODULE_BEAM,
    DREAMVM_NATIVE_MODULE_BEAM,
    DREAMVM_DEBUG_MODULE_BEAM,
    DREAMVM_SIM_MODULE_BEAM,
    ELIXIR_SUPPORT_MODULES[0].1,
    ELIXIR_SUPPORT_MODULES[1].1,
    ELIXIR_SUPPORT_MODULES[2].1,
    ELIXIR_SUPPORT_MODULES[3].1,
    ELIXIR_SUPPORT_MODULES[4].1,
    ELIXIR_SUPPORT_MODULES[5].1,
    DREAMVM_HOST_INIT_BEAM,
    DREAMVM_BOOT_DRIVER_BEAM,
    dreamvm_core_exec::DREAMVM_USER_IO_BEAM,
];
