//! Audited host ncurses boundary for pinned OTP's `prim_tty` terminfo NIFs.
//!
//! OTP calls `setupterm`, the termcap and terminfo lookups, `tparm`, and
//! `tputs` from `erts/emulator/nifs/common/prim_tty_nif.c`. It also publishes
//! ncurses' three capability-name tables. The pure Rust `terminfo` database
//! does not expose those tables or the host's padding behavior. This module
//! keeps every C pointer behind one process-wide lock and returns owned data.
//! The C signatures and table layout follow this host's `term.h`; the symbols
//! are linked explicitly from `libncursesw`.
#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_long, c_void};
use std::sync::Mutex;

const MAX_CAPABILITY_ROWS: usize = 4096;
const MAX_TPUTS_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TermcapFailure {
    /// `setupterm` or `tparm` failed with the host's current errno.
    Host(i32),
    /// The host returned a malformed or unterminated capability table.
    HostTable,
    /// A bounded output or fallible allocation could not be reserved.
    Limit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StringCapability {
    Missing,
    Invalid,
    Value(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapabilityName {
    pub name: Vec<u8>,
    pub code: Vec<u8>,
    pub full_name: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapabilityNames {
    pub bools: Vec<CapabilityName>,
    pub nums: Vec<CapabilityName>,
    pub strs: Vec<CapabilityName>,
}

// A TERMINAL pointer may move between worker threads only while this mutex
// owns it. The opaque allocation is created and freed by ncurses; all access
// and replacement are serialized through TERM_GATE. No pointer escapes the
// module's safe API.
struct SavedTerminal(*mut c_void);

// SAFETY: SavedTerminal is never dereferenced by Rust. Its only operations
// are ncurses replacement and destruction under the process-wide mutex.
unsafe impl Send for SavedTerminal {}

static TERM_GATE: Mutex<SavedTerminal> = Mutex::new(SavedTerminal(std::ptr::null_mut()));

#[link(name = "ncursesw")]
unsafe extern "C" {
    #[link_name = "setupterm"]
    fn c_setupterm(term: *const c_char, fd: c_int, errret: *mut c_int) -> c_int;
    #[link_name = "del_curterm"]
    fn c_del_curterm(term: *mut c_void) -> c_int;
    #[link_name = "cur_term"]
    static mut C_CUR_TERM: *mut c_void;
    #[link_name = "tgetnum"]
    fn c_tgetnum(name: *const c_char) -> c_int;
    #[link_name = "tgetflag"]
    fn c_tgetflag(name: *const c_char) -> c_int;
    #[link_name = "tigetstr"]
    fn c_tigetstr(name: *const c_char) -> *mut c_char;
    #[link_name = "tparm"]
    fn c_tparm(capability: *const c_char, ...) -> *mut c_char;
    #[link_name = "tputs"]
    fn c_tputs(
        capability: *const c_char,
        affcnt: c_int,
        putc: extern "C" fn(c_int) -> c_int,
    ) -> c_int;

    #[link_name = "boolnames"]
    static BOOLNAMES: *const c_char;
    #[link_name = "boolcodes"]
    static BOOLCODES: *const c_char;
    #[link_name = "boolfnames"]
    static BOOLFNAMES: *const c_char;
    #[link_name = "numnames"]
    static NUMNAMES: *const c_char;
    #[link_name = "numcodes"]
    static NUMCODES: *const c_char;
    #[link_name = "numfnames"]
    static NUMFNAMES: *const c_char;
    #[link_name = "strnames"]
    static STRNAMES: *const c_char;
    #[link_name = "strcodes"]
    static STRCODES: *const c_char;
    #[link_name = "strfnames"]
    static STRFNAMES: *const c_char;
}

fn host_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn nul_terminated(bytes: &[u8]) -> Result<Vec<u8>, TermcapFailure> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(bytes.len().saturating_add(1))
        .map_err(|_| TermcapFailure::Limit)?;
    result.extend_from_slice(bytes);
    result.push(0);
    Ok(result)
}

fn copy_c_bytes(ptr: *const c_char) -> Result<Vec<u8>, TermcapFailure> {
    // SAFETY: callers pass only a non-null pointer from a live ncurses static
    // table or a result while TERM_GATE is held. Those C strings are NUL
    // terminated and remain live through the copy.
    let source = unsafe { CStr::from_ptr(ptr) }.to_bytes();
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(source.len())
        .map_err(|_| TermcapFailure::Limit)?;
    bytes.extend_from_slice(source);
    Ok(bytes)
}

/// Replace ncurses' current TERMINAL exactly as OTP's setupterm NIF does.
pub(crate) fn setupterm() -> Result<(), TermcapFailure> {
    let mut saved = TERM_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let mut errret = 0;
    // SAFETY: null selects TERM, -1 suppresses terminal output, and errret is
    // valid for the call. The lock excludes this module's other ncurses calls.
    if unsafe { c_setupterm(std::ptr::null(), -1, &mut errret) } < 0 {
        return Err(TermcapFailure::Host(host_errno()));
    }
    if !saved.0.is_null() {
        // SAFETY: saved came from a previous successful setupterm and is no
        // longer current after the new setupterm succeeded.
        unsafe { c_del_curterm(saved.0) };
    }
    // SAFETY: ncurses set this global to its newly live TERMINAL on success;
    // TERM_GATE serializes its read and the next replacement.
    saved.0 = unsafe { C_CUR_TERM };
    Ok(())
}

/// Return the host's raw termcap numeric result, including -1 for absence.
pub(crate) fn number(name: &[u8]) -> Result<i32, TermcapFailure> {
    let name = nul_terminated(name)?;
    let _guard = TERM_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    // SAFETY: name is NUL terminated and live for the call. The gate protects
    // ncurses global terminal state.
    Ok(unsafe { c_tgetnum(name.as_ptr().cast()) })
}

/// Return the host's raw termcap flag interpretation.
pub(crate) fn flag(name: &[u8]) -> Result<bool, TermcapFailure> {
    let name = nul_terminated(name)?;
    let _guard = TERM_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    // SAFETY: name and global-state conditions are as in number().
    Ok(unsafe { c_tgetflag(name.as_ptr().cast()) != 0 })
}

/// Distinguish ncurses' absent and invalid string-capability sentinels.
pub(crate) fn string(name: &[u8]) -> Result<StringCapability, TermcapFailure> {
    let name = nul_terminated(name)?;
    let _guard = TERM_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    // SAFETY: name is NUL terminated and the returned pointer is inspected
    // and copied before the gate is released.
    let ptr = unsafe { c_tigetstr(name.as_ptr().cast()) };
    if ptr.is_null() {
        Ok(StringCapability::Missing)
    } else if ptr == usize::MAX as *mut c_char {
        Ok(StringCapability::Invalid)
    } else {
        copy_c_bytes(ptr).map(StringCapability::Value)
    }
}

fn copy_table(
    names: *const *const c_char,
    codes: *const *const c_char,
    full_names: *const *const c_char,
) -> Result<Vec<CapabilityName>, TermcapFailure> {
    let mut rows = Vec::new();
    for index in 0..MAX_CAPABILITY_ROWS {
        // SAFETY: these are the first entries of the three null-terminated
        // ncurses arrays. We inspect no more than the audited hard cap. The
        // caller holds TERM_GATE and copies each live C string immediately.
        let (name, code, full_name) =
            unsafe { (*names.add(index), *codes.add(index), *full_names.add(index)) };
        if name.is_null() || code.is_null() || full_name.is_null() {
            return Ok(rows);
        }
        rows.try_reserve(1).map_err(|_| TermcapFailure::Limit)?;
        rows.push(CapabilityName {
            name: copy_c_bytes(name)?,
            code: copy_c_bytes(code)?,
            full_name: copy_c_bytes(full_name)?,
        });
    }
    Err(TermcapFailure::HostTable)
}

/// Copy the exact host ncurses name/code/full-name tables in C array order.
pub(crate) fn capability_names() -> Result<CapabilityNames, TermcapFailure> {
    let _guard = TERM_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    // SAFETY: address_of takes the first pointer in each exported C array;
    // copy_table only reads while the library is live and TERM_GATE is held.
    unsafe {
        Ok(CapabilityNames {
            bools: copy_table(
                &raw const BOOLNAMES,
                &raw const BOOLCODES,
                &raw const BOOLFNAMES,
            )?,
            nums: copy_table(
                &raw const NUMNAMES,
                &raw const NUMCODES,
                &raw const NUMFNAMES,
            )?,
            strs: copy_table(
                &raw const STRNAMES,
                &raw const STRCODES,
                &raw const STRFNAMES,
            )?,
        })
    }
}

struct TputsOutput {
    bytes: Vec<u8>,
    failed: bool,
}

thread_local! {
    static TPUTS_OUTPUT: RefCell<Option<TputsOutput>> = const { RefCell::new(None) };
}

extern "C" fn capture_tputs_byte(value: c_int) -> c_int {
    // `try_with` and `try_borrow_mut` avoid unwinding across the C callback.
    TPUTS_OUTPUT
        .try_with(|slot| {
            let Ok(mut slot) = slot.try_borrow_mut() else {
                return -1;
            };
            let Some(output) = slot.as_mut() else {
                return -1;
            };
            if output.failed || output.bytes.len() >= MAX_TPUTS_BYTES {
                output.failed = true;
                return -1;
            }
            if output.bytes.try_reserve(1).is_err() {
                output.failed = true;
                return -1;
            }
            output.bytes.push(value as u8);
            0
        })
        .unwrap_or(-1)
}

/// Apply OTP's nine-long `tparm` ABI and capture the padded `tputs` bytes.
///
/// `params` must contain at most nine values. The selected BIF validates the
/// Erlang list before entering this source-free host operation.
pub(crate) fn expand(capability: &[u8], params: &[i64]) -> Result<Vec<u8>, TermcapFailure> {
    if params.len() > 9 {
        return Err(TermcapFailure::Limit);
    }
    let capability = nul_terminated(capability)?;
    let _guard = TERM_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let mut values = [0 as c_long; 9];
    for (slot, value) in values.iter_mut().zip(params) {
        *slot = *value as c_long;
    }
    let expanded = if params.is_empty() {
        capability.as_ptr().cast()
    } else {
        // SAFETY: capability is NUL terminated; tparm receives all nine long
        // slots as required by OTP and ncurses. The returned static buffer is
        // consumed by tputs before releasing TERM_GATE.
        let ptr = unsafe {
            c_tparm(
                capability.as_ptr().cast(),
                values[0],
                values[1],
                values[2],
                values[3],
                values[4],
                values[5],
                values[6],
                values[7],
                values[8],
            )
        };
        if ptr.is_null() {
            return Err(TermcapFailure::Host(host_errno()));
        }
        ptr.cast_const()
    };
    TPUTS_OUTPUT.with(|slot| {
        *slot.borrow_mut() = Some(TputsOutput {
            bytes: Vec::new(),
            failed: false,
        });
    });
    // SAFETY: expanded points to the still-live input or tparm result and the
    // callback captures into thread-local owned bytes under TERM_GATE.
    let status = unsafe { c_tputs(expanded, 1, capture_tputs_byte) };
    TPUTS_OUTPUT.with(|slot| {
        let Some(output) = slot.borrow_mut().take() else {
            return Err(TermcapFailure::Limit);
        };
        if status < 0 || output.failed {
            Err(TermcapFailure::Limit)
        } else {
            Ok(output.bytes)
        }
    })
}
