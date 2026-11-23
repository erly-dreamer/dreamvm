//! `dreamvm:native_info/0,1`: which of a VM's processes are Rust, and what each
//! one is.
//!
//! The runtime records a native kind, a registered type name and a pending
//! state for every native process; this module projects them for BEAM code.
//!
//! - `native_info/0` returns `{Page, Continuation}`: up to 256 `{Pid, Type}`
//!   rows in scheduler and slot order, and `'$end_of_natives'` or an opaque
//!   continuation for `native_info/1`.
//! - `native_info(Continuation)` returns the next page of the same shape. The
//!   walk is live: each page reads the processes that exist when it is asked
//!   for, after the last pid of the previous page.
//! - `native_info(Pid)` returns the native-only fields of one process, or
//!   `undefined` for a BEAM process, a dead pid or a pid of another node.
//!
//! A pid that is neither a pid nor a continuation raises `badarg`.

use dreamvm_core_actor::{NativeKind, NativePending, NativeProcess};
use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatBuildErr, CompatBuilt, CompatExceptionSpec, CompatNativeBuild,
    CompatNativeCall, CompatOutcome, CompatTermRef, CompatV1BifKind, dispatch_v1_as_core_bif,
};
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifRet, BifVal};
use dreamvm_core_word::RawWord;

use dreamvm_nif::imports::BeamImportRegistration;
#[cfg(feature = "beam")]
use dreamvm_nif::imports::registered_imports;

#[cfg(feature = "beam")]
use crate::core_host::lookup_atom_existing;
use crate::native_children::NativeChildHost;

/// Rows per page.
const PAGE: usize = 256;
const CONTINUATION_TAG: &str = "$dreamvm_native_info_cont";
const END: &str = "$end_of_natives";

/// The type a native process reports when no type was registered for it,
/// derived from its execution home.
const fn kind_type(kind: NativeKind) -> &'static str {
    match kind {
        NativeKind::RustHome | NativeKind::RustFuture => "async",
        NativeKind::RustService => "gen_server",
        NativeKind::RustFiber => "fiber",
        NativeKind::RustThread => "thread",
    }
}

const fn pending_atom(pending: NativePending) -> &'static str {
    match pending {
        NativePending::None => "none",
        NativePending::Trap => "trap",
        NativePending::Await => "await",
    }
}

/// The processes the VM serves, in scheduler and slot order.
fn native_processes(call: &CompatNativeCall<'_>) -> Vec<NativeProcess> {
    call.with_atoms(NativeChildHost::for_vm)
        .map(|host| host.node.core().inner.dir.native_processes())
        .unwrap_or_default()
}

fn pid_built<'call>(pid: RawWord) -> CompatBuilt<'call> {
    CompatBuilt::from_bif_val(BifVal::from_raw_unchecked_call(pid))
}

/// `(scheduler, slot)` orders pids the way `native_processes` does.
fn position(pid: RawWord) -> Option<(u16, u32)> {
    pid.as_pid().map(|(scheduler, _, slot)| (scheduler, slot))
}

fn type_atom(call: &CompatNativeCall<'_>, process: &NativeProcess) -> Option<String> {
    match process.type_name {
        Some(atom) => call.with_atoms(|atoms| atoms.resolve(atom)),
        None => Some(kind_type(process.kind).to_owned()),
    }
}

fn page<'call>(
    b: &mut CompatNativeBuild<'_, 'call>,
    rows: &[(RawWord, String)],
    more: bool,
) -> Result<CompatBuilt<'call>, CompatBuildErr> {
    let mut entries = Vec::with_capacity(rows.len());
    for (pid, kind) in rows {
        let kind = b.atom_str(kind)?;
        entries.push(b.tuple(&[pid_built(*pid), kind])?);
    }
    let list = b.proper_list(&entries)?;
    let continuation = match rows.last() {
        Some((last, _)) if more => {
            let tag = b.atom_str(CONTINUATION_TAG)?;
            b.tuple(&[tag, pid_built(*last)])?
        }
        _ => b.atom_str(END)?,
    };
    b.tuple(&[list, continuation])
}

/// One page of native processes after `after`, or from the start.
fn native_page<'call>(
    call: &mut CompatNativeCall<'call>,
    after: Option<(u16, u32)>,
) -> CompatOutcome<'call> {
    let mut remaining =
        native_processes(call)
            .into_iter()
            .filter(|process| match (after, position(process.pid)) {
                (Some(after), Some(at)) => at > after,
                _ => true,
            });
    let rows: Vec<(RawWord, String)> = remaining
        .by_ref()
        .take(PAGE)
        .filter_map(|process| Some((process.pid, type_atom(call, &process)?)))
        .collect();
    let more = remaining.next().is_some();
    call.return_built(|b| page(b, &rows, more))
}

/// `dreamvm:native_info/0`: the first page of native processes.
///
/// stability: experimental
fn impl_native_info_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    native_page(call, None)
}

/// VM-wide code diagnostics every native process reports.
#[derive(Default)]
struct CodeDiagnostics {
    /// Declared BEAM imports whose loaded target module does not export them,
    /// in registration order.
    dangling_imports: Vec<&'static BeamImportRegistration>,
    /// Packages whose NIF surface DREAM served for `load_nif/2`, sorted.
    nif_interceptions: Vec<&'static str>,
}

/// Without BEAM execution no module is loaded, so nothing dangles or was intercepted.
#[cfg(not(feature = "beam"))]
fn code_diagnostics(_call: &CompatNativeCall<'_>) -> CodeDiagnostics {
    CodeDiagnostics::default()
}

/// An import is dangling once its module is loaded without the function; an
/// import of a module that is not loaded yet is still pending, not dangling.
#[cfg(feature = "beam")]
fn code_diagnostics(call: &CompatNativeCall<'_>) -> CodeDiagnostics {
    let Some(code) = call
        .with_atoms(NativeChildHost::for_vm)
        .and_then(|host| host.node.core().current_code_server())
    else {
        return CodeDiagnostics::default();
    };
    let dangling_imports = call.with_atoms(|atoms| {
        registered_imports()
            .filter(|import| {
                let Some(loaded) =
                    lookup_atom_existing(atoms, import.module).and_then(|m| code.get_active(m))
                else {
                    return false;
                };
                let exported = lookup_atom_existing(atoms, import.function)
                    .zip(u8::try_from(import.arity).ok())
                    .is_some_and(|(function, arity)| loaded.find_export(function, arity).is_some());
                !exported
            })
            .collect()
    });
    CodeDiagnostics {
        dangling_imports,
        nif_interceptions: code.observed_nif_interceptions(),
    }
}

fn crate_name(kind: NativeKind) -> &'static str {
    match kind {
        NativeKind::RustFiber => "dreamvm-fiber",
        _ => "dreamvm-host-runtime",
    }
}

fn process_fields<'call>(
    b: &mut CompatNativeBuild<'_, 'call>,
    process: &NativeProcess,
    type_name: &str,
    diagnostics: &CodeDiagnostics,
    held_resources: &[(&'static str, usize)],
) -> Result<CompatBuilt<'call>, CompatBuildErr> {
    let home = if process.kind == NativeKind::RustFiber {
        "scheduler"
    } else {
        "host_runtime"
    };
    let krate = {
        let name = b.bytes(crate_name(process.kind).as_bytes())?;
        let version = b.bytes(env!("CARGO_PKG_VERSION").as_bytes())?;
        let pairs = [
            (b.atom_str("name")?, name),
            (b.atom_str("version")?, version),
        ];
        b.map_from_pairs(&pairs)?
    };
    let (rust_memory, resources_val) = if dreamvm_alloc::is_global_observed() {
        let bytes = dreamvm_alloc::origin_live_bytes(process.origin_slot);
        let mem_built = b.i64(i64::try_from(bytes).unwrap_or(i64::MAX))?;
        let mut res_list = b.nil()?;
        for &(label, count) in held_resources.iter().rev() {
            let lbl = b.atom_str(label)?;
            let cnt = b.i64(i64::try_from(count).unwrap_or(i64::MAX))?;
            let pair = b.tuple(&[lbl, cnt])?;
            res_list = b.cons(pair, res_list)?;
        }
        (mem_built, res_list)
    } else {
        let u1 = b.atom_str("unknown")?;
        let u2 = b.atom_str("unknown")?;
        (u1, u2)
    };
    let mut dangling_imports = b.nil()?;
    for import in diagnostics.dangling_imports.iter().rev() {
        let entry = [
            (b.atom_str("module")?, b.bytes(import.module.as_bytes())?),
            (
                b.atom_str("function")?,
                b.bytes(import.function.as_bytes())?,
            ),
            (b.atom_str("arity")?, b.i64(i64::from(import.arity))?),
        ];
        let entry = b.map_from_pairs(&entry)?;
        dangling_imports = b.cons(entry, dangling_imports)?;
    }
    let mut nif_interceptions = b.nil()?;
    for package in diagnostics.nif_interceptions.iter().rev() {
        let package = b.bytes(package.as_bytes())?;
        nif_interceptions = b.cons(package, nif_interceptions)?;
    }
    let fields = [
        ("type", b.atom_str(type_name)?),
        ("home", b.atom_str(home)?),
        ("crate", krate),
        ("rust_memory", rust_memory),
        ("pending", b.atom_str(pending_atom(process.pending))?),
        ("resources", resources_val),
        ("dangling_imports", dangling_imports),
        ("nif_interceptions", nif_interceptions),
    ];
    let mut pairs = Vec::with_capacity(fields.len());
    for (key, value) in fields {
        pairs.push((b.atom_str(key)?, value));
    }
    b.map_from_pairs(&pairs)
}

/// The position a continuation `{Tag, LastPid}` resumes after.
fn continuation_position(arg: CompatTermRef<'_>) -> Option<(u16, u32)> {
    if arg.tuple_len() != Some(2) {
        return None;
    }
    let (tag, last) = (arg.tuple_element(0)?, arg.tuple_element(1)?);
    if !tag.is_atom_str(CONTINUATION_TAG) || !last.is_pid() {
        return None;
    }
    position(last.raw())
}

/// `dreamvm:native_info/1`: one native process, or the next page.
///
/// stability: experimental
fn impl_native_info_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(arg) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if arg.is_pid() {
        // A pid of another node, a BEAM process and a dead pid have no native view.
        let process = native_processes(call)
            .into_iter()
            .find(|process| process.pid == arg.raw());
        let Some(process) = process else {
            return call.return_atom_str("undefined");
        };
        let Some(type_name) = type_atom(call, &process) else {
            return call.return_atom_str("undefined");
        };
        let diagnostics = code_diagnostics(call);
        let held: Vec<(&'static str, usize)> = call
            .with_atoms(NativeChildHost::for_vm)
            .zip(dreamvm_resources::core_resource::CorePid::from_raw(
                process.pid,
            ))
            .map(|(host, cpid)| host.node.core().inner.owners.held_resources_for(cpid))
            .unwrap_or_default();
        return call.return_built(|b| process_fields(b, &process, &type_name, &diagnostics, &held));
    }
    let after = continuation_position(arg);
    match after {
        Some(after) => native_page(call, Some(after)),
        None => call.raise(CompatExceptionSpec::Badarg),
    }
}

macro_rules! register_bif {
    ($entry:ident, $implementation:path, $module:literal, $function:literal, $arity:literal) => {
        fn $entry<'call>(
            env: &mut CoreBifEnv<'_, 'call, '_>,
            args: &[BifVal<'call>],
        ) -> BifRet<'call> {
            dispatch_v1_as_core_bif(env, args, CompatV1BifKind::Stateless($implementation), None)
        }

        inventory::submit! {
            CoreBifRegistration {
                module: $module,
                function: $function,
                arity: $arity,
                base_cost: 3,
                capability: None,
                is_public: true,
                wants_process: false,
                func: $entry,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($entry)),
            }
        }
    };
}

register_bif!(
    cbif_native_info_0,
    impl_native_info_0,
    "dreamvm",
    "native_info",
    0
);
register_bif!(
    cbif_native_info_1,
    impl_native_info_1,
    "dreamvm",
    "native_info",
    1
);

/// Keeps the `dreamvm:native_info/0,1` registrations linked into every VM that
/// uses this crate.
pub(crate) fn link_anchor() -> usize {
    core::hint::black_box([
        cbif_native_info_0 as *const (),
        cbif_native_info_1 as *const (),
    ])
    .len()
}
