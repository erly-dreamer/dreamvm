//! The `erl_ddll` BIFs (`erts/emulator/beam/erl_bif_ddll.c`) for a runtime
//! whose drivers are all linked in.
//!
//! OTP's driver list holds its statically linked drivers and any driver
//! `try_load/3` opened from a shared object. DREAM loads no shared objects, so
//! its list is exactly the static drivers of the pinned OTP build, and every
//! BIF answers as `erl_bif_ddll.c` does for a static or an absent driver:
//! `try_load/3` and `try_unload/2` of a static driver are
//! `{error, linked_in_driver}`, a monitor on one is answered at once with
//! `permanent`, and a monitor on any other name with `unloaded`. Loading a
//! driver from a path fails as `dlopen` does when the file is missing, and as
//! a build without `dlopen` does (`no_ddll_available`) when it exists.

use std::sync::Mutex;

use dreamvm_core_actor::{DetachedTerm, TurnOutcome};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, HDR_COLD_HANDLE, HDR_LOCAL_REF, HDR_SUBTAG_MASK,
    RawWord, TAG_BOXED, TAG_TUPLE,
};

use crate::beam_ops::{
    alloc_cons_gc, alloc_tuple_gc, collect_iodata_turn, decode_filename_string,
    raise_bif_error_with_frame, unpack_proper_list,
};
use crate::cluster::{KernelTurnCtx, KernelTurnEvent, alloc_local_ref_gc};
use crate::interp::InterpTurnEnv;

type BifResult = Result<RawWord, Result<usize, TurnOutcome>>;

/// The pinned OTP build's statically linked drivers, in the order
/// `loaded_drivers/0` lists them.
const STATIC_DRIVERS: [&str; 3] = ["tcp_inet", "udp_inet", "ram_file_drv"];

/// `ERL_DE_DYNAMIC_ERROR_OFFSET`: `{open_error, Code}` for the `dlopen`
/// message at index `i` of [`DLOPEN_ERRORS`] has `Code = -10 - i`.
const DYNAMIC_ERROR_OFFSET: i64 = -10;

/// The `dlopen` messages a failed load has reported, numbered in the order they
/// first appeared, as `find_errcode` in `erl_unix_sys_ddll.c` keeps them for
/// the whole OS process.
static DLOPEN_ERRORS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// `errcode_tab`: the load errors that have an atom, by code.
const LOAD_ERRORS: [(&str, i64); 9] = [
    ("no_error", 0),
    ("no_driver_init", -1),
    ("driver_init_failed", -2),
    ("bad_driver_name", -3),
    ("driver_name_to_long", -4),
    ("driver_incorrect_version", -5),
    ("no_ddll_available", -6),
    ("unspecified_error", -7),
    ("symbol_not_found", -8),
];

/// Evaluates an `erl_ddll` BIF, or `None` for any other function.
pub(crate) fn try_eval_erl_ddll_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Option<BifResult> {
    let call = Call {
        pc,
        reds,
        fname,
        arity,
    };
    Some(match (fname, arity) {
        ("loaded_drivers", 0) => Ok(loaded_drivers(env)),
        ("info", 2) => info(env, &call),
        ("try_load", 3) => try_load(env, &call),
        ("try_unload", 2) => try_unload(env, &call),
        ("monitor", 2) => monitor(env, kctx, &call),
        ("demonitor", 1) => demonitor(env, &call),
        ("format_error_int", 1) => format_error_int(env, &call),
        _ => return None,
    })
}

struct Call<'a> {
    pc: usize,
    reds: u32,
    fname: &'a str,
    arity: u8,
}

impl Call<'_> {
    /// Raises `error:badarg` with this BIF and its arguments on top of the stack.
    fn badarg(&self, env: &mut InterpTurnEnv<'_, '_>) -> BifResult {
        let atoms = env.atoms.expect("a BIF call has an atom table");
        let (m, f) = (atoms.intern("erl_ddll"), atoms.intern(self.fname));
        let args: Vec<RawWord> = env.regs[..usize::from(self.arity)].to_vec();
        Err(raise_bif_error_with_frame(
            env,
            self.pc,
            self.reds,
            RawWord::atom(dreamvm_core_word::ATOM_BADARG),
            m,
            f,
            &args,
            None,
        ))
    }
}

fn atom(env: &InterpTurnEnv<'_, '_>, name: &str) -> RawWord {
    RawWord::atom(
        env.atoms
            .expect("a BIF call has an atom table")
            .intern(name),
    )
}

fn is_static(name: &[u8]) -> bool {
    STATIC_DRIVERS.iter().any(|d| d.as_bytes() == name)
}

/// `pick_list_or_atom`: a driver name is a non-empty atom or any iolist.
fn driver_name(env: &InterpTurnEnv<'_, '_>, w: RawWord) -> Option<Vec<u8>> {
    match w.as_atom() {
        Some(a) => {
            let name = env.atoms?.resolve(a)?;
            (!name.is_empty()).then(|| name.into_bytes())
        }
        None => collect_iodata_turn(env.heap, w),
    }
}

fn tuple2(heap: &RegionOwner, w: RawWord) -> Option<[RawWord; 2]> {
    if w.tag() != TAG_TUPLE {
        return None;
    }
    heap.with_turn_read(w, |read, bw| {
        if read.tuple_arity(bw)? != 2 {
            return None;
        }
        Some([
            read.tuple_element_1based(bw, 1)?.raw(),
            read.tuple_element_1based(bw, 2)?.raw(),
        ])
    })
    .flatten()
}

fn tagged_pair(env: &mut InterpTurnEnv<'_, '_>, tag: u32, value: RawWord) -> RawWord {
    alloc_tuple_gc(env, &[RawWord::atom(tag), value])
}

/// `{ok, Names}` with each static driver's name as a string.
fn loaded_drivers(env: &mut InterpTurnEnv<'_, '_>) -> RawWord {
    let mut list = RawWord::nil();
    for name in STATIC_DRIVERS.iter().rev() {
        env.saved_words.push(list);
        let string = alloc_string_gc(env, name);
        list = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, string, list);
    }
    tagged_pair(env, ATOM_OK, list)
}

/// `info(Name, Item)` for a static driver: `linked_in_driver` for every item
/// but `linked_in_driver` (`true`) and `permanent` (`false`). Any other name,
/// or an unknown item, is `badarg`.
fn info(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let [name, item] = [env.regs[0], env.regs[1]];
    let Some(name) = driver_name(env, name) else {
        return call.badarg(env);
    };
    let Some(item) = item.as_atom() else {
        return call.badarg(env);
    };
    if !is_static(&name) {
        return call.badarg(env);
    }
    let atoms = env.atoms.expect("a BIF call has an atom table");
    match atoms.resolve(item).as_deref() {
        Some(
            "processes" | "driver_options" | "port_count" | "awaiting_load" | "awaiting_unload",
        ) => Ok(atom(env, "linked_in_driver")),
        Some("linked_in_driver") => Ok(RawWord::atom(ATOM_TRUE)),
        Some("permanent") => Ok(RawWord::atom(ATOM_FALSE)),
        _ => call.badarg(env),
    }
}

/// `try_load(Path, Name, Options)`. Options are `{driver_options, [kill_ports]}`,
/// `{monitor, pending_driver | pending}` and `{reload, pending_driver | pending}`.
fn try_load(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let [path, name, options] = [env.regs[0], env.regs[1], env.regs[2]];
    let Some(options) = unpack_proper_list(env.heap, options) else {
        return call.badarg(env);
    };
    let mut reload = false;
    for option in options {
        let Some([key, value]) = tuple2(env.heap, option) else {
            return call.badarg(env);
        };
        let pending = value == atom(env, "pending_driver") || value == atom(env, "pending");
        let valid = if key == atom(env, "driver_options") {
            unpack_proper_list(env.heap, value)
                .is_some_and(|opts| opts.iter().all(|&o| o == atom(env, "kill_ports")))
        } else if key == atom(env, "monitor") {
            pending
        } else if key == atom(env, "reload") {
            reload = true;
            pending
        } else {
            false
        };
        if !valid {
            return call.badarg(env);
        }
    }
    let Some(name) = driver_name(env, name) else {
        return call.badarg(env);
    };
    let Some(path) = decode_filename_string(env.heap, env.atoms, path) else {
        return call.badarg(env);
    };
    let reason = if is_static(&name) {
        atom(env, "linked_in_driver")
    } else if reload {
        atom(env, "not_loaded")
    } else {
        load_error(env, &path, &name)
    };
    Ok(tagged_pair(env, ATOM_ERROR, reason))
}

/// What loading `<Path>/<Name>.so` reports: the `dlopen` message for a file
/// that cannot be opened, or `no_ddll_available` for one this runtime would
/// have to load.
fn load_error(env: &mut InterpTurnEnv<'_, '_>, path: &str, name: &[u8]) -> RawWord {
    let mut file = path.trim_end_matches(['/', '\\']).as_bytes().to_vec();
    file.push(b'/');
    file.extend_from_slice(name);
    file.extend_from_slice(b".so");
    // The name's bytes reach the path as they are, as `erl_bif_ddll.c` copies them.
    #[cfg(unix)]
    let file = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(file);
    #[cfg(not(unix))]
    let file = String::from_utf8_lossy(&file).into_owned();
    // `dlopen` names the file first; `erts_sys_ddll_open_noext` drops that prefix.
    let message = match std::fs::metadata(&file).map_err(|e| e.kind()) {
        Err(std::io::ErrorKind::NotFound) => {
            "cannot open shared object file: No such file or directory"
        }
        Err(std::io::ErrorKind::NotADirectory) => "cannot open shared object file: Not a directory",
        Err(std::io::ErrorKind::PermissionDenied) => {
            "cannot open shared object file: Permission denied"
        }
        _ => return atom(env, "no_ddll_available"),
    };
    let code = {
        let mut errors = DLOPEN_ERRORS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = errors
            .iter()
            .position(|&m| m == message)
            .unwrap_or_else(|| {
                errors.push(message);
                errors.len() - 1
            });
        DYNAMIC_ERROR_OFFSET - index as i64
    };
    alloc_tuple_gc(env, &[atom(env, "open_error"), RawWord::small(code)])
}

/// `try_unload(Name, Options)`. Options are `kill_ports` and
/// `{monitor, pending_driver | pending}`.
fn try_unload(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let [name, options] = [env.regs[0], env.regs[1]];
    let Some(options) = unpack_proper_list(env.heap, options) else {
        return call.badarg(env);
    };
    for option in options {
        let valid = option == atom(env, "kill_ports")
            || tuple2(env.heap, option).is_some_and(|[key, value]| {
                key == atom(env, "monitor")
                    && (value == atom(env, "pending_driver") || value == atom(env, "pending"))
            });
        if !valid {
            return call.badarg(env);
        }
    }
    let Some(name) = driver_name(env, name) else {
        return call.badarg(env);
    };
    let reason = if is_static(&name) {
        atom(env, "linked_in_driver")
    } else {
        atom(env, "not_loaded")
    };
    Ok(tagged_pair(env, ATOM_ERROR, reason))
}

/// `monitor(driver, {Name, loaded | unloaded | unloaded_only})`. No driver ever
/// changes state, so the monitor fires at once: `{'UP', Ref, driver, Name,
/// permanent}` for a static driver, `{'DOWN', Ref, driver, Name, unloaded}`
/// for any other name (`notify_when_loaded`, `notify_when_unloaded`).
fn monitor(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    call: &Call<'_>,
) -> BifResult {
    if env.regs[0] != atom(env, "driver") {
        return call.badarg(env);
    }
    let Some([name_term, when]) = tuple2(env.heap, env.regs[1]) else {
        return call.badarg(env);
    };
    let Some(name) = driver_name(env, name_term) else {
        return call.badarg(env);
    };
    if ![
        atom(env, "loaded"),
        atom(env, "unloaded"),
        atom(env, "unloaded_only"),
    ]
    .contains(&when)
    {
        return call.badarg(env);
    }
    let (kind, tag) = if is_static(&name) {
        (atom(env, "UP"), atom(env, "permanent"))
    } else {
        (atom(env, "DOWN"), atom(env, "unloaded"))
    };
    let mref = alloc_local_ref_gc(env, dreamvm_core_word::alloc_ref_id());
    env.saved_words.push(mref);
    // Allocating the reference may have collected, so read the name again.
    let name_term = tuple2(env.heap, env.regs[1]).map_or(RawWord::nil(), |[n, _]| n);
    let mref = *env.saved_words.last().expect("the reference was saved");
    let msg = alloc_tuple_gc(env, &[kind, mref, atom(env, "driver"), name_term, tag]);
    // OTP queues the answer as a system message (`notify_proc`), which no send
    // trace or sequential token sees, so it bypasses the guest send path.
    let target = env.self_pid;
    let payload = DetachedTerm::from_owner(env.heap, msg);
    kctx.events.push(KernelTurnEvent::Send { target, payload });
    Ok(env.saved_words.pop().expect("the reference was saved"))
}

/// `demonitor(Ref)`: `true` for any internal reference, as no driver monitor
/// stays registered.
fn demonitor(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    if is_internal_ref(env.heap, env.regs[0]) {
        Ok(RawWord::atom(ATOM_TRUE))
    } else {
        call.badarg(env)
    }
}

/// A reference this node made: a plain reference or a resource handle.
fn is_internal_ref(heap: &RegionOwner, w: RawWord) -> bool {
    w.tag() == TAG_BOXED
        && heap
            .with_turn_read(w, |read, _| {
                let sub = read.space_slice(w.0).get(w.ptr_index())?.0 & HDR_SUBTAG_MASK;
                Some(sub == HDR_LOCAL_REF || sub == HDR_COLD_HANDLE)
            })
            .flatten()
            .unwrap_or(false)
}

/// `format_error_int(Error)`: the text of a soft error or a load error.
fn format_error_int(env: &mut InterpTurnEnv<'_, '_>, call: &Call<'_>) -> BifResult {
    let error = env.regs[0];
    let atoms = env.atoms.expect("a BIF call has an atom table");
    let text = match error.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
        Some("inconsistent") => {
            Some("Driver name and/or driver options are inconsistent with currently loaded driver")
        }
        Some("linked_in_driver") => {
            Some("Driver is statically linked and cannot be loaded/unloaded")
        }
        Some("permanent") => Some("DDLL driver is permanent an cannot be unloaded/loaded"),
        Some("not_loaded") => Some("DDLL driver is not loaded"),
        Some("not_loaded_by_this_process") => Some("DDLL driver was not loaded by this process"),
        Some("not_pending") => Some("DDLL load not pending for this driver name"),
        Some("already_loaded") => Some("DDLL driver is already loaded successfully"),
        Some("pending_reload") => Some("Driver reloading is already pending"),
        Some("pending_process") => {
            Some("Driver is loaded by others when attempting option {reload, pending_driver}")
        }
        Some(other) => LOAD_ERRORS
            .iter()
            .find(|(name, _)| *name == other)
            .map(|&(_, code)| load_error_text(code)),
        None => tuple2(env.heap, error)
            .filter(|[tag, _]| *tag == atom(env, "open_error"))
            .and_then(|[_, code]| code.as_small())
            .map(load_error_text),
    };
    match text {
        Some(text) => Ok(alloc_string_gc(env, text)),
        None => call.badarg(env),
    }
}

/// `erts_ddll_error`, with `erts_sys_ddll_error` for the codes below.
fn load_error_text(code: i64) -> &'static str {
    match code {
        0 => "No error",
        -1 => "No driver init in dynamic library",
        -2 => "Driver init failed",
        -3 => "Bad driver name",
        -4 => "Driver name to long",
        -5 => "Driver compiled with incorrect version of erl_driver.h",
        -6 => "DDLL functionality not available on this platform",
        -7 => "Unspecified dynamic library error",
        -8 => "Symbol not found in dynamic library",
        code if code > DYNAMIC_ERROR_OFFSET => "Unspecified error",
        code => {
            let errors = DLOPEN_ERRORS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            usize::try_from(DYNAMIC_ERROR_OFFSET - code)
                .ok()
                .and_then(|index| errors.get(index).copied())
                .unwrap_or("Unknown dlload error")
        }
    }
}

fn alloc_string_gc(env: &mut InterpTurnEnv<'_, '_>, text: &str) -> RawWord {
    let mut list = RawWord::nil();
    for &b in text.as_bytes().iter().rev() {
        list = alloc_cons_gc(env, RawWord::small(i64::from(b)), list);
    }
    list
}
