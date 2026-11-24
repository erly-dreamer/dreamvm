#![forbid(unsafe_code)]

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
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
use dreamvm_core_word::RawWord;

use dreamvm_nif::imports::BeamImportRegistration;
#[cfg(feature = "beam-core")]
use dreamvm_nif::imports::registered_imports;

#[cfg(feature = "beam-core")]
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
fn native_processes(env: &CoreBifEnv<'_, '_, '_>) -> Vec<NativeProcess> {
    NativeChildHost::for_vm(env.atoms)
        .map(|host| host.node.core().inner.dir.native_processes())
        .unwrap_or_default()
}

/// `(scheduler, slot)` orders pids the way `native_processes` does.
fn position(pid: RawWord) -> Option<(u16, u32)> {
    pid.as_pid().map(|(scheduler, _, slot)| (scheduler, slot))
}

fn type_atom(env: &CoreBifEnv<'_, '_, '_>, process: &NativeProcess) -> Option<String> {
    match process.type_name {
        Some(atom) => env.atoms.resolve(atom),
        None => Some(kind_type(process.kind).to_owned()),
    }
}

fn page(
    env: &mut CoreBifEnv<'_, '_, '_>,
    rows: &[(RawWord, String)],
    more: bool,
) -> Result<RawWord, BifErr> {
    let mut entries = Vec::with_capacity(rows.len());
    for (pid, kind) in rows {
        let kind = env.intern_atom(kind)?;
        entries.push(env.alloc_tuple(&[*pid, kind])?);
    }
    let list = env.alloc_proper_list(&entries)?;
    let continuation = match rows.last() {
        Some((last, _)) if more => {
            let tag = env.intern_atom(CONTINUATION_TAG)?;
            env.alloc_tuple(&[tag, *last])?
        }
        _ => env.intern_atom(END)?,
    };
    env.alloc_tuple(&[list, continuation])
}

/// One page of native processes after `after`, or from the start.
fn native_page<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    after: Option<(u16, u32)>,
) -> BifRet<'call> {
    let mut remaining =
        native_processes(env)
            .into_iter()
            .filter(|process| match (after, position(process.pid)) {
                (Some(after), Some(at)) => at > after,
                _ => true,
            });
    let rows: Vec<(RawWord, String)> = remaining
        .by_ref()
        .take(PAGE)
        .filter_map(|process| Some((process.pid, type_atom(env, &process)?)))
        .collect();
    let more = remaining.next().is_some();
    match page(env, &rows, more) {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// `dreamvm:native_info/0`: the first page of native processes.
///
/// stability: experimental
fn impl_native_info_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    native_page(env, None)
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
#[cfg(not(feature = "beam-core"))]
fn code_diagnostics(_env: &CoreBifEnv<'_, '_, '_>) -> CodeDiagnostics {
    CodeDiagnostics::default()
}

/// An import is dangling once its module is loaded without the function; an
/// import of a module that is not loaded yet is still pending, not dangling.
#[cfg(feature = "beam-core")]
fn code_diagnostics(env: &CoreBifEnv<'_, '_, '_>) -> CodeDiagnostics {
    let Some(code) =
        NativeChildHost::for_vm(env.atoms).and_then(|host| host.node.core().current_code_server())
    else {
        return CodeDiagnostics::default();
    };
    let dangling_imports = registered_imports()
        .filter(|import| {
            let Some(loaded) =
                lookup_atom_existing(env.atoms, import.module).and_then(|m| code.get_active(m))
            else {
                return false;
            };
            let exported = lookup_atom_existing(env.atoms, import.function)
                .zip(u8::try_from(import.arity).ok())
                .is_some_and(|(function, arity)| loaded.find_export(function, arity).is_some());
            !exported
        })
        .collect();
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

fn process_fields(
    env: &mut CoreBifEnv<'_, '_, '_>,
    process: &NativeProcess,
    type_name: &str,
    diagnostics: &CodeDiagnostics,
    held_resources: &[(&'static str, usize)],
) -> Result<RawWord, BifErr> {
    let home = if process.kind == NativeKind::RustFiber {
        "scheduler"
    } else {
        "host_runtime"
    };
    let krate = {
        let name = env.alloc_bytes(crate_name(process.kind).as_bytes())?;
        let version = env.alloc_bytes(env!("CARGO_PKG_VERSION").as_bytes())?;
        let pairs = [
            (env.intern_atom("name")?, name),
            (env.intern_atom("version")?, version),
        ];
        env.alloc_map_from_pairs(&pairs)?
    };
    let (rust_memory, resources_val) = if dreamvm_alloc::is_global_observed() {
        let bytes = dreamvm_alloc::origin_live_bytes(process.origin_slot);
        let mem_built = env.alloc_i64(i64::try_from(bytes).unwrap_or(i64::MAX));
        let mut res_list = RawWord::nil();
        for &(label, count) in held_resources.iter().rev() {
            let lbl = env.intern_atom(label)?;
            let cnt = env.alloc_i64(i64::try_from(count).unwrap_or(i64::MAX));
            let pair = env.alloc_tuple(&[lbl, cnt])?;
            res_list = env.alloc_cons(pair, res_list);
        }
        (mem_built, res_list)
    } else {
        let u1 = env.intern_atom("unknown")?;
        let u2 = env.intern_atom("unknown")?;
        (u1, u2)
    };
    let mut dangling_imports = RawWord::nil();
    for import in diagnostics.dangling_imports.iter().rev() {
        let entry = [
            (
                env.intern_atom("module")?,
                env.alloc_bytes(import.module.as_bytes())?,
            ),
            (
                env.intern_atom("function")?,
                env.alloc_bytes(import.function.as_bytes())?,
            ),
            (
                env.intern_atom("arity")?,
                env.alloc_i64(i64::from(import.arity)),
            ),
        ];
        let entry = env.alloc_map_from_pairs(&entry)?;
        dangling_imports = env.alloc_cons(entry, dangling_imports);
    }
    let mut nif_interceptions = RawWord::nil();
    for package in diagnostics.nif_interceptions.iter().rev() {
        let package = env.alloc_bytes(package.as_bytes())?;
        nif_interceptions = env.alloc_cons(package, nif_interceptions);
    }
    let fields = [
        ("type", env.intern_atom(type_name)?),
        ("home", env.intern_atom(home)?),
        ("crate", krate),
        ("rust_memory", rust_memory),
        ("pending", env.intern_atom(pending_atom(process.pending))?),
        ("resources", resources_val),
        ("dangling_imports", dangling_imports),
        ("nif_interceptions", nif_interceptions),
    ];
    let mut pairs = Vec::with_capacity(fields.len());
    for (key, value) in fields {
        pairs.push((env.intern_atom(key)?, value));
    }
    env.alloc_map_from_pairs(&pairs)
}

/// The position a continuation `{Tag, LastPid}` resumes after.
fn continuation_position(env: &CoreBifEnv<'_, '_, '_>, arg: RawWord) -> Option<(u16, u32)> {
    let elems = env.tuple_elements(arg)?;
    let &[tag, last] = elems else {
        return None;
    };
    if !env.is_atom_str(tag, CONTINUATION_TAG) || !env.is_pid(last) {
        return None;
    }
    position(last)
}

/// `dreamvm:native_info/1`: one native process, or the next page.
///
/// stability: experimental
fn impl_native_info_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg) = args.first().map(|v| v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    if env.is_pid(arg) {
        // A pid of another node, a BEAM process and a dead pid have no native view.
        let process = native_processes(env)
            .into_iter()
            .find(|process| process.pid == arg);
        let Some(process) = process else {
            return env.ret_atom_str("undefined");
        };
        let Some(type_name) = type_atom(env, &process) else {
            return env.ret_atom_str("undefined");
        };
        let diagnostics = code_diagnostics(env);
        let held: Vec<(&'static str, usize)> = NativeChildHost::for_vm(env.atoms)
            .zip(dreamvm_resources::core_resource::CorePid::from_raw(
                process.pid,
            ))
            .map(|(host, cpid)| host.node.core().inner.owners.held_resources_for(cpid))
            .unwrap_or_default();
        return match process_fields(env, &process, &type_name, &diagnostics, &held) {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        };
    }
    let after = continuation_position(env, arg);
    match after {
        Some(after) => native_page(env, Some(after)),
        None => BifRet::err(BifErr::BadArg),
    }
}

macro_rules! register_bif {
    ($entry:ident, $implementation:path, $module:literal, $function:literal, $arity:literal) => {
        fn $entry<'call>(
            env: &mut CoreBifEnv<'_, 'call, '_>,
            args: &[BifVal<'call>],
        ) -> BifRet<'call> {
            $implementation(env, args)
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
