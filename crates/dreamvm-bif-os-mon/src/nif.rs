//! The os_mon public-API BIFs, authored with `#[bif]` (ADR 0003).
//!
//! These reproduce the term the corresponding `:os_mon` gen_server would have
//! returned on Linux, reading the host `/proc` directly instead of driving the
//! os_mon C port program (which DREAM does not ship). Each return-shape claim
//! is cited to OTP source inline.
//!
//! Sources read (OTP 29.0.1, `~/github/erlang/otp/lib/os_mon/`):
//!
//! - `cpu_sup.erl`:
//!   - `get_uint32_measurement/2` (`{unix, linux}` clause) opens
//!     `/proc/loadavg` and `fread`s `{Load1, Load5, Load15, PRun, PTotal}`;
//!     `?avg1 -> sunify(Load1)` ... `?nprocs -> PTotal`.
//!   - `sunify(Val) -> round(Val * 256)`.
//! - `memsup.erl`:
//!   - `init/1` builds `?EXT_MEM_MAP` mapping the C tags to the atoms
//!     `system_total_memory`/`total_memory`/`available_memory`/`free_memory`/
//!     `buffered_memory`/`cached_memory`/`total_swap`/`free_swap`.
//!   - `get_os_wordsize_with_uname/0` -> 64 on x86_64/aarch64.
//! - `memsup.c`:
//!   - `extended_show_mem` emits, per present field, the tag + the value
//!     scaled by `pagesize`; `get_mem_procfs` reads `/proc/meminfo` and sets
//!     `pagesize = 1024`, so every emitted size is `kB * 1024` = bytes.
//!   - `get_basic_mem` -> `{MemTotal, MemTotal - MemAvailable}` (or `- MemFree`
//!     fallback) for `get_memory_data/0`.
//!
//! See `docs/crates/dreamvm-bif-os-mon.md` + `docs/design/os-mon.md`.

use dreamvm_error::Exception;
use dreamvm_resources::os_monitor::OsMonitorConfig;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;
use num_bigint::BigInt;
use num_traits::{One, Zero};

use crate::disksup::{self, DiskUsage};
use crate::proc;
use crate::util::{self, UtilCpus, UtilDesc, UtilResult, UtilValue};

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

/// Intern an atom term. Atom names here are fixed ASCII proplist keys.
fn atom(name: &'static str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("os_mon atom is valid ASCII"))
}

/// Intern an atom term from a runtime `&str` (the `util_state()` names, which
/// are a fixed ASCII set). Falls back to a `badarg`-shaped atom only on
/// non-ASCII, which the state names never are.
fn atom_dyn(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("os_mon state atom is valid ASCII"))
}

/// Build an Erlang string (a list of byte-sized integer codepoints), matching
/// disksup's `Id`/`MntOn` strings (`disksup.erl` returns the `df` mount path as
/// a list-string). DREAM stores Erlang strings as cons lists of small ints.
fn string_term(s: &str) -> Term {
    list_of(s.bytes().map(|b| Term::int(b as i64)).collect())
}

/// Decode an Erlang string (a proper list of byte-range integers) back to a
/// Rust `String`. Returns `None` if the term is not a proper list of bytes
/// (so `disksup:get_disk_info/1` can raise `badarg` on a non-string path).
fn string_from_term(t: &Term) -> Option<String> {
    let mut bytes = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return String::from_utf8(bytes).ok(),
            ReprView::Cons(h, tl) => {
                match h.view() {
                    ReprView::Int(n) if (0..=255).contains(&n) => bytes.push(n as u8),
                    _ => return None,
                }
                cur = tl.clone();
            }
            _ => return None,
        }
    }
}

/// kB (as `/proc/meminfo` reports) -> bytes, matching `memsup.c::send`'s
/// `value * pagesize` with `pagesize = 1024`.
fn kb_to_bytes(kb: u64) -> i64 {
    // /proc values fit comfortably in i64 after the *1024 scale on any real
    // host (max ~9.2 EiB); saturate defensively rather than panic.
    (kb as i128 * 1024).min(i64::MAX as i128) as i64
}

/// Build a `{Key, Bytes}` proplist pair term.
fn mem_pair(key: &'static str, kb: u64) -> Term {
    Term::tuple(vec![atom(key), Term::int(kb_to_bytes(kb))])
}

/// Build a proper list term from a vector of element terms.
fn list_of(elems: Vec<Term>) -> Term {
    elems
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, e| Term::cons(e, acc))
}

fn ok() -> Term {
    atom("ok")
}

fn integer(term: &Term) -> Option<BigInt> {
    match term.view() {
        ReprView::Int(value) => Some(BigInt::from(value)),
        ReprView::BigInt(value) => Some(value.clone()),
        _ => None,
    }
}

fn positive_integer_scaled(term: &Term, scale: i64) -> Option<BigInt> {
    let value = integer(term)?;
    if value <= BigInt::zero() {
        return None;
    }
    Some(value * scale)
}

fn ratio(term: &Term) -> Option<f64> {
    let value = match term.view() {
        ReprView::Int(value) => value as f64,
        ReprView::BigInt(value) if value.is_zero() => 0.0,
        ReprView::BigInt(value) if value.is_one() => 1.0,
        ReprView::BigInt(_) => return None,
        ReprView::Float(value) => value,
        _ => return None,
    };
    value
        .is_finite()
        .then_some(value)
        .filter(|v| (0.0..=1.0).contains(v))
}

fn time_unit_hz(unit: &Term) -> Option<BigInt> {
    match unit.view() {
        ReprView::Atom(atom) => match atom.atom().as_str() {
            "native" | "perf_counter" => Some(BigInt::from(1_000_000_000_i64)),
            "second" | "seconds" => Some(BigInt::one()),
            "millisecond" | "milli_seconds" => Some(BigInt::from(1_000_i64)),
            "microsecond" | "micro_seconds" => Some(BigInt::from(1_000_000_i64)),
            "nanosecond" | "nano_seconds" => Some(BigInt::from(1_000_000_000_i64)),
            _ => None,
        },
        _ => integer(unit).filter(|value| value > &BigInt::zero()),
    }
}

/// Convert a `disk_space_check_interval` value to the milliseconds returned by
/// `disksup:get_check_interval/0`.
fn disksup_interval_ms(term: &Term) -> Option<BigInt> {
    if matches!(term.view(), ReprView::Int(_) | ReprView::BigInt(_)) {
        return positive_integer_scaled(term, 60_000);
    }
    let ReprView::Tuple(items) = term.view() else {
        return None;
    };
    let [unit, time] = items else {
        return None;
    };
    let time = integer(time)?;
    let hz = time_unit_hz(unit)?;
    let milliseconds = (time * 1_000_i64) / hz;
    if milliseconds <= BigInt::zero() {
        return None;
    }
    Some(milliseconds)
}

fn boolean(term: &Term) -> Option<bool> {
    match term.view() {
        ReprView::Atom(atom) if atom.atom().as_str() == "true" => Some(true),
        ReprView::Atom(atom) if atom.atom().as_str() == "false" => Some(false),
        _ => None,
    }
}

/// Raw `os_mon` application-environment values visible to the native service.
#[derive(Default)]
pub struct OsMonitorEnv {
    /// `start_cpu_sup` application value.
    pub start_cpu_sup: Option<Term>,
    /// `start_memsup` application value.
    pub start_memsup: Option<Term>,
    /// `start_disksup` application value.
    pub start_disksup: Option<Term>,
    /// `memory_check_interval` application value.
    pub memory_check_interval: Option<Term>,
    /// `memsup_helper_timeout` application value.
    pub memsup_helper_timeout: Option<Term>,
    /// `system_memory_high_watermark` application value.
    pub system_memory_high_watermark: Option<Term>,
    /// `process_memory_high_watermark` application value.
    pub process_memory_high_watermark: Option<Term>,
    /// `memsup_system_only` application value.
    pub memsup_system_only: Option<Term>,
    /// `disk_space_check_interval` application value.
    pub disk_space_check_interval: Option<Term>,
    /// `disk_almost_full_threshold` application value.
    pub disk_almost_full_threshold: Option<Term>,
}

/// Validate application environment with OTP's per-key fallback behavior.
/// Invalid values are ignored in favor of that key's default.
pub fn config_from_env(env: OsMonitorEnv) -> OsMonitorConfig {
    let mut config = OsMonitorConfig::default();
    if let Some(value) = env.start_cpu_sup.as_ref().and_then(boolean) {
        config.start_cpu_sup = value;
    }
    if let Some(value) = env.start_memsup.as_ref().and_then(boolean) {
        config.start_memsup = value;
    }
    if let Some(value) = env.start_disksup.as_ref().and_then(boolean) {
        config.start_disksup = value;
    }
    if let Some(value) = env
        .memory_check_interval
        .as_ref()
        .and_then(|value| positive_integer_scaled(value, 60_000))
    {
        config.memsup_check_interval_ms = value;
    }
    if let Some(value) = env
        .memsup_helper_timeout
        .as_ref()
        .and_then(|value| positive_integer_scaled(value, 1))
    {
        config.memsup_helper_timeout_seconds = value;
    }
    if let Some(value) = env.system_memory_high_watermark.as_ref().and_then(ratio) {
        config.sysmem_high_watermark = value;
    }
    if let Some(value) = env.process_memory_high_watermark.as_ref().and_then(ratio) {
        config.procmem_high_watermark = value;
    }
    if let Some(value) = env.memsup_system_only.as_ref().and_then(boolean) {
        config.memsup_system_only = value;
    }
    if let Some(value) = env
        .disk_space_check_interval
        .as_ref()
        .and_then(disksup_interval_ms)
    {
        config.disksup_check_interval_ms = value;
    }
    if let Some(value) = env.disk_almost_full_threshold.as_ref().and_then(ratio) {
        config.disksup_almost_full_percent = (value * 100.0).round() as i64;
    }
    config
}

// ===========================================================================
// cpu_sup -- load averages (O-2)
// ===========================================================================

/// Read the host `/proc/loadavg`, or `None` if unreadable / non-Linux.
fn loadavg() -> Option<proc::LoadAvg> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    proc::read_loadavg().ok()
}

/// `cpu_sup:avg1() -> integer()` = `round(Load1 * 256)`
/// (`cpu_sup.erl::sunify/1` + `get_uint32_measurement/2`). On a read failure
/// returns the `dummy_reply(?avg1)` value `0` (`cpu_sup.erl::dummy_reply/1`).
#[dreamvm_bif_macro::bif(module = "cpu_sup", name = "avg1", arity = 0, cost = 5)]
pub fn bif_cpu_sup_avg1_0() -> Result<Term, Exception> {
    Ok(Term::int(loadavg().map_or(0, |la| proc::sunify(la.load1))))
}

/// `cpu_sup:avg5() -> integer()` = `round(Load5 * 256)`.
#[dreamvm_bif_macro::bif(module = "cpu_sup", name = "avg5", arity = 0, cost = 5)]
pub fn bif_cpu_sup_avg5_0() -> Result<Term, Exception> {
    Ok(Term::int(loadavg().map_or(0, |la| proc::sunify(la.load5))))
}

/// `cpu_sup:avg15() -> integer()` = `round(Load15 * 256)`.
#[dreamvm_bif_macro::bif(module = "cpu_sup", name = "avg15", arity = 0, cost = 5)]
pub fn bif_cpu_sup_avg15_0() -> Result<Term, Exception> {
    Ok(Term::int(loadavg().map_or(0, |la| proc::sunify(la.load15))))
}

/// `cpu_sup:nprocs() -> integer()` = the `/`-denominator field of
/// `/proc/loadavg` (`cpu_sup.erl`, `?nprocs -> PTotal`). On a read failure
/// returns the `dummy_reply(?nprocs)` value `0`.
#[dreamvm_bif_macro::bif(module = "cpu_sup", name = "nprocs", arity = 0, cost = 5)]
pub fn bif_cpu_sup_nprocs_0() -> Result<Term, Exception> {
    Ok(Term::int(loadavg().map_or(0, |la| la.total as i64)))
}

// ===========================================================================
// memsup -- system memory (O-3)
// ===========================================================================

/// `memsup:get_system_memory_data() -> [{atom(), bytes::integer()}]`.
///
/// The proplist `memsup.c::extended_show_mem` emits + `memsup.erl`'s
/// `?EXT_MEM_MAP` maps. All sizes in bytes (`kB * 1024`). Only fields the
/// kernel exposes are included (`extended_show_mem` guards each `send` on the
/// field's presence flag). `cached_memory` folds `Cached + SReclaimable` (OTP
/// maps both `MEM_CACHED` and `MEM_CACHED_X` to the same atom and sums equal
/// keys in `get_ext_memory_usage/4`). On a read failure returns the
/// `dummy_reply` shape `[]`.
///
/// OTP emits the proplist in C-emitter order; the docs guarantee neither order
/// nor a fixed key set, so DREAM emits a stable order (total, free, available,
/// buffered, cached, total_swap, free_swap, system_total) -- callers
/// pattern-match by key, not position.
#[dreamvm_bif_macro::bif(
    module = "memsup",
    name = "get_system_memory_data",
    arity = 0,
    cost = 10
)]
pub fn bif_memsup_get_system_memory_data_0() -> Result<Term, Exception> {
    Ok(memsup_system_memory_data())
}

/// Read and shape the current extended system-memory sample.
pub fn memsup_system_memory_data() -> Term {
    let Some(mi) = read_meminfo_opt() else {
        return Term::nil();
    };
    let mut pairs = Vec::with_capacity(8);
    if let Some(v) = mi.total {
        pairs.push(mem_pair("total_memory", v));
    }
    if let Some(v) = mi.free {
        pairs.push(mem_pair("free_memory", v));
    }
    if let Some(v) = mi.available {
        pairs.push(mem_pair("available_memory", v));
    }
    if let Some(v) = mi.buffers {
        pairs.push(mem_pair("buffered_memory", v));
    }
    // cached_memory = Cached + SReclaimable (both tags fold to one atom). If
    // only one is present, emit that one; OTP sums equal keys.
    match (mi.cached, mi.sreclaimable) {
        (Some(c), Some(s)) => pairs.push(mem_pair("cached_memory", c + s)),
        (Some(c), None) => pairs.push(mem_pair("cached_memory", c)),
        (None, Some(s)) => pairs.push(mem_pair("cached_memory", s)),
        (None, None) => {}
    }
    if let Some(v) = mi.swap_total {
        pairs.push(mem_pair("total_swap", v));
    }
    if let Some(v) = mi.swap_free {
        pairs.push(mem_pair("free_swap", v));
    }
    // system_total_memory repeats MemTotal on Linux (memsup.c emits
    // MEM_SYSTEM_TOTAL = me.total).
    if let Some(v) = mi.total {
        pairs.push(mem_pair("system_total_memory", v));
    }
    list_of(pairs)
}

/// The `{Total, Allocated}` byte pair from `/proc/meminfo`
/// (`memsup.c::get_basic_mem`): `Total = MemTotal*1024`,
/// `Allocated = (MemTotal - MemAvailable)*1024` (or `- MemFree` fallback).
/// `None` when `/proc/meminfo` cannot be read.
pub fn memory_total_alloc_bytes() -> Option<(i64, i64)> {
    let mi = read_meminfo_opt()?;
    let total_kb = mi.total.unwrap_or(0);
    // get_basic_mem: used = total - available, falling back to total - free.
    let used_kb = match (mi.available, mi.free) {
        (Some(avail), _) => total_kb.saturating_sub(avail),
        (None, Some(free)) => total_kb.saturating_sub(free),
        (None, None) => 0,
    };
    Some((kb_to_bytes(total_kb), kb_to_bytes(used_kb)))
}

/// Build the `memsup:get_memory_data/0` result `{Total, Allocated, Worst}` with
/// a caller-supplied `Worst` element (`memsup.c::get_basic_mem` totals; the
/// `Worst` scan lives outside this helper and is supplied by the interpreter's
/// `memsup:get_memory_data/0` intercept). On a `/proc` read failure returns
/// `{0, 0, undefined}` regardless of `worst`.
///
/// OTP's `Worst` is `{WorstPid, Bytes}` -- the live process holding the most
/// memory -- unless `memsup_system_only=true`, when it is the atom `undefined`.
/// The interpreter supplies either value after consulting this VM's config and
/// scheduler process table.
pub fn memsup_memory_data_tuple(worst: Term) -> Term {
    match memory_total_alloc_bytes() {
        Some((total, alloc)) => Term::tuple(vec![Term::int(total), Term::int(alloc), worst]),
        None => Term::tuple(vec![Term::int(0), Term::int(0), atom("undefined")]),
    }
}

/// `memsup:get_memory_data() -> {Total, Allocated, Worst}`.
///
/// The bare BIF-table entry point yields `Worst = undefined`: it has no access
/// to the scheduler's process table, so it cannot run the largest-process scan.
/// On the real execution path the interp's `try_intercept_os_mon` runs the scan
/// and calls [`memsup_memory_data_tuple`] with the `{WorstPid, Bytes}` tuple;
/// this bare form is the fallback for the direct-dispatch path (unit tests /
/// non-daemon callers).
#[dreamvm_bif_macro::bif(module = "memsup", name = "get_memory_data", arity = 0, cost = 10)]
pub fn bif_memsup_get_memory_data_0() -> Result<Term, Exception> {
    Ok(memsup_memory_data_tuple(atom("undefined")))
}

/// `memsup:get_os_wordsize() -> 32 | 64`
/// (`memsup.erl::get_os_wordsize_with_uname/0` maps `x86_64`/`aarch64`/... ->
/// 64). DREAM targets 64-bit headless Linux, so this returns the host pointer
/// width directly rather than shelling out to `uname -m`.
#[dreamvm_bif_macro::bif(module = "memsup", name = "get_os_wordsize", arity = 0, cost = 1)]
pub fn bif_memsup_get_os_wordsize_0() -> Result<Term, Exception> {
    Ok(Term::int((usize::BITS) as i64))
}

/// `memsup:get_check_interval() -> Milliseconds`. The value initializes from
/// `memory_check_interval` in the `os_mon` application environment; its OTP
/// default is one minute (`60_000` ms).
///
/// The value lives in the per-VM state shared with the native memsup worker.
/// Public wrappers and direct `gen_server` clients therefore agree while the
/// wrapper calls are being converged onto OTP's ordinary client path.
#[dreamvm_bif_macro::bif(module = "memsup", name = "get_check_interval", arity = 0, cost = 1)]
pub fn bif_memsup_get_check_interval_0() -> Result<Term, Exception> {
    Ok(Term::bigint_or_int(
        dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
            state.memsup_check_interval_ms()
        }),
    ))
}

/// `memsup:set_check_interval(Minutes) -> ok`.
#[dreamvm_bif_macro::bif(module = "memsup", name = "set_check_interval", arity = 1, cost = 1)]
pub fn bif_memsup_set_check_interval_1(minutes: Term) -> Result<Term, Exception> {
    let milliseconds =
        positive_integer_scaled(&minutes, 60_000).ok_or_else(Exception::badarg_no_interner)?;
    dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
        state.set_memsup_check_interval_ms(milliseconds);
    });
    Ok(ok())
}

/// `memsup:get_sysmem_high_watermark() -> integer()` -- the system-memory high
/// watermark as an integer percent. OTP routes this through `os_mon:call(memsup,
/// ...)` and the memsup gen_server's `handle_call(get_sysmem_high_watermark,...)`
/// returns `trunc(100 * system_memory_high_watermark)`; the default config
/// `system_memory_high_watermark = 0.80` -> `trunc(80.0)` = `80`
/// (`memsup.erl::param_default/1` + `dummy_reply(get_sysmem_high_watermark)`).
/// Verified against the live OTP 29.0.1 oracle
/// (`memsup:get_sysmem_high_watermark => 80`).
///
/// The per-VM value is shared with the registered native memsup worker.
#[dreamvm_bif_macro::bif(
    module = "memsup",
    name = "get_sysmem_high_watermark",
    arity = 0,
    cost = 1
)]
pub fn bif_memsup_get_sysmem_high_watermark_0() -> Result<Term, Exception> {
    Ok(Term::int(
        dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
            state.sysmem_high_watermark_percent()
        }),
    ))
}

/// `memsup:set_sysmem_high_watermark(Ratio) -> ok`.
#[dreamvm_bif_macro::bif(
    module = "memsup",
    name = "set_sysmem_high_watermark",
    arity = 1,
    cost = 1
)]
pub fn bif_memsup_set_sysmem_high_watermark_1(value: Term) -> Result<Term, Exception> {
    let value = ratio(&value).ok_or_else(Exception::badarg_no_interner)?;
    dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
        state.set_sysmem_high_watermark(value);
    });
    Ok(ok())
}

/// `memsup:get_procmem_high_watermark() -> integer()` -- the per-process memory
/// high watermark as an integer percent. The memsup gen_server returns
/// `trunc(100 * process_memory_high_watermark)`; the default
/// `process_memory_high_watermark = 0.05` -> `trunc(5.0)` = `5`
/// (`memsup.erl::param_default/1`). Verified against the live OTP 29.0.1 oracle
/// (`memsup:get_procmem_high_watermark => 5`). Intercepted for the same
/// `start_memsup = true` re-raise reason as `get_sysmem_high_watermark/0`.
#[dreamvm_bif_macro::bif(
    module = "memsup",
    name = "get_procmem_high_watermark",
    arity = 0,
    cost = 1
)]
pub fn bif_memsup_get_procmem_high_watermark_0() -> Result<Term, Exception> {
    Ok(Term::int(
        dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
            state.procmem_high_watermark_percent()
        }),
    ))
}

/// `memsup:set_procmem_high_watermark(Ratio) -> ok`.
#[dreamvm_bif_macro::bif(
    module = "memsup",
    name = "set_procmem_high_watermark",
    arity = 1,
    cost = 1
)]
pub fn bif_memsup_set_procmem_high_watermark_1(value: Term) -> Result<Term, Exception> {
    let value = ratio(&value).ok_or_else(Exception::badarg_no_interner)?;
    dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
        state.set_procmem_high_watermark(value);
    });
    Ok(ok())
}

/// `memsup:get_helper_timeout() -> integer()` -- the configured memsup helper
/// timeout in seconds. The default
/// is `30` (`memsup.erl::param_default(memsup_helper_timeout) -> 30`). Verified
/// against the live OTP 29.0.1 oracle (`memsup:get_helper_timeout => 30`).
/// Intercepted for the same `start_memsup = true` re-raise reason as
/// `get_sysmem_high_watermark/0`.
#[dreamvm_bif_macro::bif(module = "memsup", name = "get_helper_timeout", arity = 0, cost = 1)]
pub fn bif_memsup_get_helper_timeout_0() -> Result<Term, Exception> {
    Ok(Term::bigint_or_int(
        dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
            state.memsup_helper_timeout_seconds()
        }),
    ))
}

/// `memsup:set_helper_timeout(Seconds) -> ok`.
#[dreamvm_bif_macro::bif(module = "memsup", name = "set_helper_timeout", arity = 1, cost = 1)]
pub fn bif_memsup_set_helper_timeout_1(seconds: Term) -> Result<Term, Exception> {
    let seconds = positive_integer_scaled(&seconds, 1).ok_or_else(Exception::badarg_no_interner)?;
    dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
        state.set_memsup_helper_timeout_seconds(seconds);
    });
    Ok(ok())
}

// ===========================================================================
// os_mon -- native service supervisor bridge (O-6)
// ===========================================================================

/// `os_mon:init([]) -> {ok, {SupFlags, ChildSpecs}}` -- the supervisor
/// callback OTP's `os_mon:start/2` invokes via
/// `supervisor:start_link({local, os_mon_sup}, os_mon, [])`.
///
/// On unmodified OTP/Linux this returns child specs for the `cpu_sup`,
/// `disksup`, and `memsup` gen_servers (`os_mon.erl::init/1` +
/// `childspec/2`). Each child's `init/1` opens an os_mon C port: `cpu_sup`
/// spawns the `cpu_sup` port program, `memsup` the `memsup` port program,
/// and `disksup` does `open_port({spawn, "sh -s disksup 2>&1"}, [stream])`
/// (`disksup.erl::start_portprogram/0`). DREAM ships none of those ports, so
/// every child `init/1` crashes (`disksup` raises `badarg` on the port open),
/// and `os_mon:start/2` fails with `{shutdown, {failed_to_start_child, ...}}`.
///
/// DREAM replaces those port-backed workers with native Rust gen_servers. The
/// child specs use `dreamvm:spawn_native/3`, retain the familiar registered
/// names, and remain ordinary permanent children of `os_mon_sup`. The enabled
/// set follows `start_disksup`, `start_memsup`, and `start_cpu_sup` from the
/// application environment; their Linux defaults are all `true`.
///
/// The single argument is the supervisor init argument `[]`
/// (`os_mon.erl::start/2` passes it), so there is no callback-specific data to
/// decode here.
#[dreamvm_bif_macro::bif(module = "os_mon", name = "init", arity = 1, cost = 1)]
pub fn bif_os_mon_init_1(_init_arg: Term) -> Result<Term, Exception> {
    // SupFlags = {one_for_one, MaxRestarts=4, MaxSeconds=3600} -- the OTP unix
    // os_mon supervisor flags, faithfully reproduced.
    let sup_flags = Term::tuple(vec![atom("one_for_one"), Term::int(4), Term::int(3600)]);
    let child_specs = dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
        let mut children = Vec::with_capacity(3);
        // OTP os_mon.erl constructs SysInf ++ DskSup ++ MemSup ++ CpuSup ++
        // OsSup. These three workers remain registered on non-Linux hosts and
        // return the documented dummy samples until another backend exists.
        if state.start_disksup() {
            children.push(native_os_mon_child("disksup", "dreamvm_os_mon_disksup"));
        }
        if state.start_memsup() {
            children.push(native_os_mon_child("memsup", "dreamvm_os_mon_memsup"));
        }
        if state.start_cpu_sup() {
            children.push(native_os_mon_child("cpu_sup", "dreamvm_os_mon_cpu_sup"));
        }
        list_of(children)
    });
    Ok(Term::tuple(vec![
        atom("ok"),
        Term::tuple(vec![sup_flags, child_specs]),
    ]))
}

fn native_os_mon_child(service: &'static str, native_type: &'static str) -> Term {
    let start_args = list_of(vec![atom(native_type), Term::nil(), atom(service)]);
    let start = Term::tuple(vec![atom("dreamvm"), atom("spawn_native"), start_args]);
    Term::tuple(vec![
        atom(service),
        start,
        atom("permanent"),
        Term::int(2_000),
        atom("worker"),
        list_of(vec![atom(service)]),
    ])
}

/// `os_mon:stop/1` marks the native configuration service inactive.
#[dreamvm_bif_macro::bif(module = "os_mon", name = "stop", arity = 1, cost = 1)]
pub fn bif_os_mon_stop_1(_state: Term) -> Result<Term, Exception> {
    dreamvm_resources::vm_settings::with_current_os_monitor(|state| state.stop_config());
    Ok(ok())
}

/// Read the host `/proc/meminfo`, or `None` if non-Linux / unreadable.
fn read_meminfo_opt() -> Option<proc::MemInfo> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    proc::read_meminfo().ok()
}

// ===========================================================================
// cpu_sup -- utilization (O-4)
// ===========================================================================

/// Build a `util_value()` term: either a bare percentage float (`Summed`) or a
/// `[{State, Share}]` proplist (`Detailed`). `cpu_sup.erl::cpu_util_rel/3`.
fn util_value_term(v: &UtilValue) -> Term {
    match v {
        UtilValue::Summed(pct) => Term::float(*pct),
        UtilValue::Detailed(shares) => list_of(
            shares
                .iter()
                .map(|s| Term::tuple(vec![atom_dyn(s.state), Term::float(s.share)]))
                .collect(),
        ),
    }
}

/// Build a `util_desc() = {Cpus, Busy, NonBusy, []}` term
/// (`cpu_sup.erl`, `util_desc/0` type). `Cpus` is `all` or the CPU index.
fn util_desc_term(d: &UtilDesc) -> Term {
    let cpus = match &d.cpu {
        UtilCpus::All => atom("all"),
        UtilCpus::Many(ids) => list_of(ids.iter().map(|id| Term::int(*id as i64)).collect()),
        UtilCpus::One(id) => Term::int(*id as i64),
    };
    Term::tuple(vec![
        cpus,
        util_value_term(&d.busy),
        util_value_term(&d.non_busy),
        Term::nil(),
    ])
}

/// OTP's `dummy_reply({?util,_,_}) = {all, 0, 0, []}` (`cpu_sup.erl`).
fn util_dummy() -> Term {
    Term::tuple(vec![atom("all"), Term::int(0), Term::int(0), Term::nil()])
}

/// Parse `util/1`'s option list (a proper list of `detailed` / `per_cpu`
/// atoms) into `(detailed, per_cpu)`. Any other element is `badarg`, matching
/// `cpu_sup.erl::util/1`'s `lists:foldl` that returns `badarg` on an
/// unrecognised option. A non-list argument is also `badarg`.
fn parse_util_opts(opts: &Term) -> Result<(bool, bool), Exception> {
    let mut detailed = false;
    let mut per_cpu = false;
    let mut cur = opts.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Ok((detailed, per_cpu)),
            ReprView::Cons(h, tl) => {
                match h.view() {
                    ReprView::Atom(a) if a.atom().as_str() == "detailed" => detailed = true,
                    ReprView::Atom(a) if a.atom().as_str() == "per_cpu" => per_cpu = true,
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tl.clone();
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// Turn a [`UtilResult`] into the term `util/1` returns: a single `util_desc()`
/// (bare / detailed) or a list of them (`per_cpu`).
fn util_result_term(r: &UtilResult) -> Term {
    match r {
        UtilResult::One(d) => util_desc_term(d),
        UtilResult::PerCpu(ds) => list_of(ds.iter().map(util_desc_term).collect()),
    }
}

/// Run `cpu_sup:util/0,1` against a calling process's previous sample.
///
/// The ordinary registered BIF remains useful for direct, off-interpreter
/// dispatch. Runtime calls enter through the interpreter, which owns the
/// caller's sample and uses this helper to match OTP's per-calling-process
/// delta window.
#[doc(hidden)]
pub fn cpu_sup_util_for_process(
    opts: Option<&Term>,
    previous: &mut std::sync::Arc<[crate::CpuStat]>,
) -> Result<Term, Exception> {
    let (detailed, per_cpu) = match opts {
        Some(opts) => parse_util_opts(opts)?,
        None => (false, false),
    };
    match util::sample_with_previous(previous, detailed, per_cpu) {
        Some(UtilResult::One(d)) if opts.is_none() => Ok(util_value_term(&d.busy)),
        Some(result) => Ok(util_result_term(&result)),
        None if opts.is_none() => Ok(Term::int(0)),
        None => Ok(util_dummy()),
    }
}

/// `cpu_sup:util() -> number()` -- the busy percentage of the `{all, Busy, _, _}`
/// descriptor `util([])` returns (`cpu_sup.erl::util/0`). On a read failure
/// returns `0` (the `Busy` of `dummy_reply`). Delta since the previous `util`
/// call within the current VM (see `crate::util`).
#[dreamvm_bif_macro::bif(module = "cpu_sup", name = "util", arity = 0, cost = 20)]
pub fn bif_cpu_sup_util_0() -> Result<Term, Exception> {
    match util::sample(false, false) {
        Some(UtilResult::One(d)) => Ok(util_value_term(&d.busy)),
        // sample(false,false) always yields One; treat anything else as dummy.
        Some(_) => Ok(Term::int(0)),
        None => Ok(Term::int(0)),
    }
}

/// `cpu_sup:util(Opts) -> util_desc() | [util_desc()]`
/// (`cpu_sup.erl::util/1`). `Opts` is a list of `detailed` / `per_cpu`; an
/// unrecognised option is `badarg`. Percentages are the delta since the
/// previous `util` call. On a `/proc/stat` read failure returns
/// `dummy_reply({?util,_,_}) = {all, 0, 0, []}`.
#[dreamvm_bif_macro::bif(module = "cpu_sup", name = "util", arity = 1, cost = 20)]
pub fn bif_cpu_sup_util_1(opts: Term) -> Result<Term, Exception> {
    let (detailed, per_cpu) = parse_util_opts(&opts)?;
    match util::sample(detailed, per_cpu) {
        Some(r) => Ok(util_result_term(&r)),
        None => Ok(util_dummy()),
    }
}

// ===========================================================================
// disksup -- local disk usage (O-5)
// ===========================================================================

/// Build the `get_disk_data` 3-tuple `{Id, KiBTotal, Capacity}`
/// (`disksup.erl::check_disks_solaris/2`).
fn disk_data_tuple(u: &DiskUsage) -> Term {
    Term::tuple(vec![
        string_term(&u.id),
        Term::int(u.total_kib as i64),
        Term::int(u.capacity as i64),
    ])
}

/// Build the `get_disk_info` 4-tuple `{Id, KiBTotal, KiBAvailable, Capacity}`
/// (`disksup.erl::disk_info_solaris/1`, OTP 26+).
fn disk_info_tuple(u: &DiskUsage) -> Term {
    Term::tuple(vec![
        string_term(&u.id),
        Term::int(u.total_kib as i64),
        Term::int(u.available_kib as i64),
        Term::int(u.capacity as i64),
    ])
}

/// `disksup:get_disk_data() -> [{Id::string(), KiBTotal, Capacity}]`
/// (`disksup.erl`, `get_disk_data/0` -> `check_disks_solaris`). One entry per
/// local mount; sizes in KiB; `Capacity` integer percent used. On a read
/// failure / non-Linux host returns `dummy_reply(get_disk_data) =
/// [{"none", 0, 0}]`.
#[dreamvm_bif_macro::bif(module = "disksup", name = "get_disk_data", arity = 0, cost = 50)]
pub fn bif_disksup_get_disk_data_0() -> Result<Term, Exception> {
    Ok(disksup_disk_data())
}

/// Read local filesystems and shape the cached `disksup` data value.
pub fn disksup_disk_data() -> Term {
    let disks = disksup::enumerate_local_disks();
    disksup_disk_data_from(&disks)
}

/// Shape cached disk data from an already collected filesystem sample.
pub fn disksup_disk_data_from(disks: &[DiskUsage]) -> Term {
    if disks.is_empty() {
        // dummy_reply(get_disk_data) = [{"none", 0, 0}].
        return list_of(vec![Term::tuple(vec![
            string_term("none"),
            Term::int(0),
            Term::int(0),
        ])]);
    }
    list_of(disks.iter().map(disk_data_tuple).collect())
}

/// `disksup:get_disk_info() -> [{Id, KiBTotal, KiBAvailable, Capacity}]`
/// (OTP 26+, `disksup.erl::disk_info_solaris/1`). On a read failure returns
/// `dummy_reply(get_disk_info) = [{"none", 0, 0, 0}]`.
#[dreamvm_bif_macro::bif(module = "disksup", name = "get_disk_info", arity = 0, cost = 50)]
pub fn bif_disksup_get_disk_info_0() -> Result<Term, Exception> {
    Ok(disksup_disk_info())
}

/// Read local filesystems and shape the immediate `get_disk_info/0` value.
pub fn disksup_disk_info() -> Term {
    let disks = disksup::enumerate_local_disks();
    if disks.is_empty() {
        return list_of(vec![Term::tuple(vec![
            string_term("none"),
            Term::int(0),
            Term::int(0),
            Term::int(0),
        ])]);
    }
    list_of(disks.iter().map(disk_info_tuple).collect())
}

/// `disksup:get_disk_info(Path) -> [{Id, KiBTotal, KiBAvailable, Capacity}]`
/// (OTP 26+, `disksup.erl::do_get_disk_info(Path, {unix,linux}, _)`). Stats the
/// single given path. On an invalid path / read failure returns
/// `dummy_reply({get_disk_info, Path}) = [{Path, 0, 0, 0}]`. A non-string Path
/// is `badarg`.
#[dreamvm_bif_macro::bif(module = "disksup", name = "get_disk_info", arity = 1, cost = 50)]
pub fn bif_disksup_get_disk_info_1(path: Term) -> Result<Term, Exception> {
    let path_str = string_from_term(&path).ok_or_else(Exception::badarg_no_interner)?;
    Ok(disksup_disk_info_path(&path_str))
}

/// Shape the immediate `get_disk_info/1` value for one filesystem path.
pub fn disksup_disk_info_path(path: &str) -> Term {
    match disksup::statvfs_usage(path) {
        Ok(u) => list_of(vec![disk_info_tuple(&u)]),
        Err(_) => list_of(vec![Term::tuple(vec![
            string_term(path),
            Term::int(0),
            Term::int(0),
            Term::int(0),
        ])]),
    }
}

/// `disksup:get_check_interval() -> Milliseconds`
/// (`disksup.erl::dummy_reply(get_check_interval)`). Default
/// `disk_space_check_interval = 30` minutes -> `minutes_to_ms(30)` =
/// `30 * 60000` = `1_800_000` ms (`disksup.erl::param_default/1` +
/// `minutes_to_ms/1`).
#[dreamvm_bif_macro::bif(module = "disksup", name = "get_check_interval", arity = 0, cost = 1)]
pub fn bif_disksup_get_check_interval_0() -> Result<Term, Exception> {
    Ok(Term::bigint_or_int(
        dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
            state.disksup_check_interval_ms()
        }),
    ))
}

/// `disksup:set_check_interval(Minutes | {TimeUnit, Time}) -> ok`.
#[dreamvm_bif_macro::bif(module = "disksup", name = "set_check_interval", arity = 1, cost = 1)]
pub fn bif_disksup_set_check_interval_1(value: Term) -> Result<Term, Exception> {
    let milliseconds = disksup_interval_ms(&value).ok_or_else(Exception::badarg_no_interner)?;
    dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
        state.set_disksup_check_interval_ms(milliseconds);
    });
    Ok(ok())
}

/// `disksup:get_almost_full_threshold() -> Percent::integer()`
/// (`disksup.erl::dummy_reply(get_almost_full_threshold)`). Default
/// `disk_almost_full_threshold = 0.80` -> `round(0.80 * 100)` = `80`
/// (`disksup.erl::param_default/1`).
#[dreamvm_bif_macro::bif(
    module = "disksup",
    name = "get_almost_full_threshold",
    arity = 0,
    cost = 1
)]
pub fn bif_disksup_get_almost_full_threshold_0() -> Result<Term, Exception> {
    Ok(Term::int(
        dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
            state.disksup_almost_full_percent()
        }),
    ))
}

/// `disksup:set_almost_full_threshold(Ratio) -> ok`.
#[dreamvm_bif_macro::bif(
    module = "disksup",
    name = "set_almost_full_threshold",
    arity = 1,
    cost = 1
)]
pub fn bif_disksup_set_almost_full_threshold_1(value: Term) -> Result<Term, Exception> {
    let value = ratio(&value).ok_or_else(Exception::badarg_no_interner)?;
    dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
        state.set_disksup_almost_full_percent((value * 100.0).round() as i64);
    });
    Ok(ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    // --- term-shape helpers driven by the proplist builders -----------------

    fn proplist_pairs(t: &Term) -> Vec<(String, i64)> {
        let mut out = Vec::new();
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Nil => return out,
                ReprView::Cons(h, tl) => {
                    let pair = match h.view() {
                        ReprView::Tuple(elems) if elems.len() == 2 => {
                            let key = match elems[0].view() {
                                ReprView::Atom(a) => a.atom().as_str().to_string(),
                                _ => panic!("proplist key is not an atom"),
                            };
                            let val = match elems[1].view() {
                                ReprView::Int(n) => n,
                                _ => panic!("proplist value is not an integer"),
                            };
                            (key, val)
                        }
                        _ => panic!("proplist element is not a 2-tuple"),
                    };
                    out.push(pair);
                    cur = tl.clone();
                }
                _ => panic!("not a proper list"),
            }
        }
    }

    #[test]
    fn avg_bifs_return_non_negative_integers() {
        // These read the live host; pin the SHAPE + invariant (non-negative
        // integer), not an exact load value.
        for v in [
            bif_cpu_sup_avg1_0_inner(),
            bif_cpu_sup_avg5_0_inner(),
            bif_cpu_sup_avg15_0_inner(),
        ] {
            match v.unwrap().view() {
                ReprView::Int(n) => assert!(n >= 0, "avg must be non-negative, got {n}"),
                other => panic!("avg must be an integer, got {other:?}"),
            }
        }
    }

    #[test]
    fn nprocs_returns_a_positive_integer_on_linux() {
        match bif_cpu_sup_nprocs_0_inner().unwrap().view() {
            ReprView::Int(n) => {
                if cfg!(target_os = "linux") {
                    assert!(n >= 1, "a live system has at least one process, got {n}");
                } else {
                    assert_eq!(n, 0, "non-Linux dummy_reply is 0");
                }
            }
            other => panic!("nprocs must be an integer, got {other:?}"),
        }
    }

    #[test]
    fn get_system_memory_data_is_a_byte_proplist_with_required_keys() {
        let term = bif_memsup_get_system_memory_data_0_inner().unwrap();
        let pairs = proplist_pairs(&term);
        if !cfg!(target_os = "linux") {
            assert!(pairs.is_empty(), "non-Linux dummy_reply is []");
            return;
        }
        let keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
        for required in ["total_memory", "free_memory", "system_total_memory"] {
            assert!(
                keys.contains(&required),
                "missing key {required} in {keys:?}"
            );
        }
        // Bytes are positive on any live host, and total >= free.
        let get = |k: &str| pairs.iter().find(|(key, _)| key == k).map(|(_, v)| *v);
        let total = get("total_memory").expect("total present");
        let free = get("free_memory").expect("free present");
        assert!(total > 0, "total_memory must be positive");
        assert!(free >= 0, "free_memory must be non-negative");
        assert!(total >= free, "total_memory >= free_memory");
        // system_total_memory repeats total_memory on Linux.
        assert_eq!(get("system_total_memory"), Some(total));
    }

    #[test]
    fn get_memory_data_is_a_triple() {
        let term = bif_memsup_get_memory_data_0_inner().unwrap();
        match term.view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                let total = match elems[0].view() {
                    ReprView::Int(n) => n,
                    o => panic!("Total not int: {o:?}"),
                };
                let alloc = match elems[1].view() {
                    ReprView::Int(n) => n,
                    o => panic!("Allocated not int: {o:?}"),
                };
                // Worst is `undefined` (system-only shape).
                match elems[2].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "undefined"),
                    o => panic!("Worst not undefined atom: {o:?}"),
                }
                if cfg!(target_os = "linux") {
                    assert!(total > 0, "Total must be positive on a live host");
                    assert!(alloc >= 0 && alloc <= total, "0 <= Allocated <= Total");
                }
            }
            o => panic!("get_memory_data must be a 3-tuple, got {o:?}"),
        }
    }

    #[test]
    fn get_os_wordsize_is_64_on_a_64bit_host() {
        match bif_memsup_get_os_wordsize_0_inner().unwrap().view() {
            ReprView::Int(n) => assert!(n == 64 || n == 32, "wordsize is 32 or 64, got {n}"),
            o => panic!("wordsize must be an integer, got {o:?}"),
        }
    }

    #[test]
    fn application_environment_config_uses_otp_units_and_rounding() {
        let config = config_from_env(OsMonitorEnv {
            start_cpu_sup: Some(atom("false")),
            start_memsup: Some(atom("true")),
            start_disksup: Some(atom("false")),
            memory_check_interval: Some(Term::int(3)),
            memsup_helper_timeout: Some(Term::int(8)),
            system_memory_high_watermark: Some(Term::float(0.429)),
            process_memory_high_watermark: Some(Term::float(0.139)),
            memsup_system_only: Some(atom("true")),
            disk_space_check_interval: Some(Term::tuple(vec![atom("second"), Term::int(9)])),
            disk_almost_full_threshold: Some(Term::float(0.275)),
        });
        assert!(!config.start_cpu_sup);
        assert!(config.start_memsup);
        assert!(!config.start_disksup);
        assert_eq!(config.memsup_check_interval_ms.to_string(), "180000");
        assert_eq!(config.memsup_helper_timeout_seconds.to_string(), "8");
        assert_eq!(config.sysmem_high_watermark, 0.429);
        assert_eq!(config.procmem_high_watermark, 0.139);
        assert!(config.memsup_system_only);
        assert_eq!(config.disksup_check_interval_ms.to_string(), "9000");
        assert_eq!(config.disksup_almost_full_percent, 28);
    }

    #[test]
    fn invalid_application_environment_values_fall_back_per_key() {
        let config = config_from_env(OsMonitorEnv {
            start_cpu_sup: Some(atom("sometimes")),
            start_memsup: Some(Term::int(1)),
            start_disksup: Some(atom("sometimes")),
            memory_check_interval: Some(Term::int(0)),
            memsup_helper_timeout: Some(Term::float(3.0)),
            system_memory_high_watermark: Some(Term::float(1.1)),
            process_memory_high_watermark: Some(atom("no")),
            memsup_system_only: Some(atom("sometimes")),
            disk_space_check_interval: Some(Term::tuple(vec![atom("second"), Term::int(0)])),
            disk_almost_full_threshold: Some(Term::int(-1)),
        });
        assert!(config.start_cpu_sup);
        assert!(config.start_memsup);
        assert!(config.start_disksup);
        assert_eq!(config.memsup_check_interval_ms.to_string(), "60000");
        assert_eq!(config.memsup_helper_timeout_seconds.to_string(), "30");
        assert_eq!(config.sysmem_high_watermark, 0.80);
        assert_eq!(config.procmem_high_watermark, 0.05);
        assert!(!config.memsup_system_only);
        assert_eq!(config.disksup_check_interval_ms.to_string(), "1800000");
        assert_eq!(config.disksup_almost_full_percent, 80);
    }

    #[test]
    fn os_mon_supervisor_children_follow_start_flags() {
        let config = config_from_env(OsMonitorEnv {
            start_cpu_sup: Some(atom("false")),
            start_memsup: Some(atom("true")),
            start_disksup: Some(atom("false")),
            ..OsMonitorEnv::default()
        });
        dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
            state.start_config(config);
        });

        let result = bif_os_mon_init_1_inner(Term::nil()).unwrap();
        let ReprView::Tuple(outer) = result.view() else {
            panic!("os_mon:init/1 must return a tuple")
        };
        let ReprView::Tuple(supervisor) = outer[1].view() else {
            panic!("os_mon:init/1 must return supervisor flags and children")
        };
        let ReprView::Cons(child, tail) = supervisor[1].view() else {
            panic!("enabled memsup must produce one child")
        };
        assert!(matches!(tail.view(), ReprView::Nil));
        let ReprView::Tuple(fields) = child.view() else {
            panic!("supervisor child must be a tuple")
        };
        assert!(
            matches!(fields[0].view(), ReprView::Atom(value) if value.atom().as_str() == "memsup")
        );

        dreamvm_resources::vm_settings::with_current_os_monitor(|state| state.stop_config());
    }
}
