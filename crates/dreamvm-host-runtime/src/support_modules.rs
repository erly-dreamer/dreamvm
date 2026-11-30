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
/// an in-memory archive, unless `code_path` already resolves `Elixir.DreamVM`
/// (the embedded Elixir carries these modules). They are not loaded: like
/// Elixir's own modules, each loads on its first call. Returns the added
/// `ebin`.
#[cfg(feature = "beam-core")]
pub fn add_elixir_support_path(
    code_path: &mut dreamvm_core_code::CodePath,
) -> Option<std::path::PathBuf> {
    static ARCHIVE: std::sync::OnceLock<dreamvm_core_code::EmbeddedArchive> =
        std::sync::OnceLock::new();
    if matches!(
        code_path.resolve_module_name_cow("Elixir.DreamVM"),
        Ok(Some(_))
    ) {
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

/// Loads `__dreamvm_dirty_typed_park:await_slot/3`, the export a caller of an
/// off-scheduler native job parks in until the job finishes, unless the code
/// server (restored from a boot snapshot, say) already has it.
#[cfg(feature = "beam-core")]
pub(crate) fn register_dirty_typed_park(
    cs: &mut dreamvm_core_code::CodeServer,
    atoms: &dreamvm_core_word::AtomTable,
) {
    let mod_atom = atoms.intern(dreamvm_nif::typed_bif::DIRTY_TYPED_PARK_MOD);
    if cs.active_id_of(mod_atom).is_none() {
        let _ = cs.register_module(dirty_typed_park_module(atoms));
    }
}

/// A one-function module whose `await_slot/3` calls the native park.
#[cfg(feature = "beam-core")]
fn dirty_typed_park_module(atoms: &dreamvm_core_word::AtomTable) -> dreamvm_core_code::CodeModule {
    use dreamvm_core_code::{
        BifIC, CodeModule, FunLabelDesc, FunctionDesc, Insn, InsnTypeHints, Opcode,
    };
    use dreamvm_core_heap::origin_alloc::{Code, OriginAlloc};
    use dreamvm_core_word::RawWord;
    use std::sync::Arc;

    let mod_atom = atoms.intern(dreamvm_nif::typed_bif::DIRTY_TYPED_PARK_MOD);
    let fun_atom = atoms.intern(dreamvm_nif::typed_bif::DIRTY_TYPED_PARK_FUN);
    let arity = 3_u8;
    let insns = [Insn::pack_ri32(Opcode::BNop, 1, 0, 0), Insn::ret(0)];
    let mut m = CodeModule::new(mod_atom, &insns, Arc::from([RawWord::nil()]), &[], 0);
    let mut fns = Vec::with_capacity_in(1, OriginAlloc::<Code>::new());
    fns.push(FunctionDesc {
        fun_atom,
        arity,
        is_exported: true,
        func_info_pc: 0,
        entry_pc: 0,
    });
    m.functions = fns.into_boxed_slice();
    let mut exps = Vec::with_capacity_in(1, OriginAlloc::<Code>::new());
    exps.push(FunLabelDesc {
        fun_atom,
        arity: u32::from(arity),
        label: 1,
        entry_pc: 0,
    });
    m.exports_table = exps.into_boxed_slice();
    let mut hints = Vec::with_capacity_in(2, OriginAlloc::<Code>::new());
    hints.push(InsnTypeHints::default());
    hints.push(InsnTypeHints::default());
    m.insn_type_hints = hints.into_boxed_slice();
    let mut bics = Vec::with_capacity_in(1, OriginAlloc::<Code>::new());
    bics.push(BifIC::new(0));
    m.bif_ics = bics.into_boxed_slice();
    m.exports.insert((fun_atom, arity), 0);
    m.x_regs_needed = u32::from(arity);
    m.mark_func_jit_refused(0);
    m
}
