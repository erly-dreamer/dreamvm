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
/// the `dreamvm_grain` module it calls, as `(module, beam)` pairs. They load
/// on first use, as Elixir's own modules do; see [`add_elixir_support_path`].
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
    DREAMVM_GRAIN_MODULE_BEAM,
    DREAMVM_HOST_INIT_BEAM,
    DREAMVM_BOOT_DRIVER_BEAM,
    dreamvm_core_exec::DREAMVM_USER_IO_BEAM,
];

/// The virtual root of the archive that holds [`ELIXIR_SUPPORT_MODULES`].
#[cfg(feature = "beam-core")]
const ELIXIR_SUPPORT_ROOT: &str = "/__dreamvm_elixir_support__";

/// Put [`ELIXIR_SUPPORT_MODULES`] at the end of `code_path`, as an `ebin` in
/// an in-memory archive, unless `code_path` already resolves every module
/// in the list. They are not loaded: like
/// Elixir's own modules, each loads on its first call. Returns the added
/// `ebin`.
#[cfg(feature = "beam-core")]
pub fn add_elixir_support_path(
    code_path: &mut dreamvm_core_code::CodePath,
) -> Option<std::path::PathBuf> {
    static ARCHIVE: std::sync::OnceLock<dreamvm_core_code::EmbeddedArchive> =
        std::sync::OnceLock::new();
    if ELIXIR_SUPPORT_MODULES
        .iter()
        .all(|(module, _)| matches!(code_path.resolve_module_name_cow(module), Ok(Some(_))))
    {
        return None;
    }
    let archive = ARCHIVE.get_or_init(|| {
        let files: Vec<(String, &[u8])> = ELIXIR_SUPPORT_MODULES
            .iter()
            .map(|&(module, bytes)| (format!("lib/dreamvm_elixir/ebin/{module}.beam"), bytes))
            .collect();
        let files: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(path, bytes)| (path.as_str(), *bytes))
            .collect();
        dreamvm_core_code::EmbeddedArchive::from_files(ELIXIR_SUPPORT_ROOT, &files)
    });
    let ebin = std::path::Path::new(ELIXIR_SUPPORT_ROOT).join("lib/dreamvm_elixir/ebin");
    code_path.add_embedded_archive(archive.clone());
    code_path.add_pathz(ebin.clone());
    Some(ebin)
}

/// `__dreamvm_dirty_typed_park:await_slot/3`, the NIF stub a caller of an
/// off-scheduler native job parks in until the job finishes
/// (`sources/__dreamvm_dirty_typed_park.erl`).
#[cfg(feature = "beam-core")]
pub(crate) const DIRTY_TYPED_PARK_BEAM: &[u8] =
    include_bytes!("../fixtures/__dreamvm_dirty_typed_park.beam");

/// Loads [`DIRTY_TYPED_PARK_BEAM`] unless the code server (restored from a
/// boot snapshot, say) already has it.
///
/// Its atoms are VM-owned, so a VM with a guest atom quota stages them into
/// its frozen base first. Without that, a table with no room for them refuses
/// the module with the loader's error.
#[cfg(feature = "beam-core")]
pub(crate) fn register_dirty_typed_park(
    cs: &mut dreamvm_core_code::CodeServer,
    atoms: &dreamvm_core_word::AtomTable,
) -> Result<(), dreamvm_core_code::beam_loader::BeamLoadError> {
    let mod_atom = atoms
        .try_intern(dreamvm_nif::typed_bif::DIRTY_TYPED_PARK_MOD)
        .map_err(dreamvm_core_code::beam_loader::BeamLoadError::AtomTableFull)?;
    if cs.active_id_of(mod_atom).is_none() {
        let module = dreamvm_core_code::beam_loader::load_beam_module_with(
            DIRTY_TYPED_PARK_BEAM,
            atoms,
            cs.load_options(),
        )?;
        let _ = cs.register_module(module);
    }
    Ok(())
}
