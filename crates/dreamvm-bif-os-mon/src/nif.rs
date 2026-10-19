//! Native `os_mon` readers, term builders, and application callbacks.
//!
//! The registered native workers use these helpers to reproduce the
//! terms OTP's `cpu_sup`, `memsup`, and `disksup` gen_servers return
//! on Linux. DREAM reads `/proc` directly rather than driving private
//! os_mon port programs. Only `os_mon:init/1` and `os_mon:stop/1` are
//! registered BIF callbacks; the public metric functions remain ordinary
//! OTP bytecode and reach these helpers through the workers.

use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall, NativeOutcome,
};
use dreamvm_resources::os_monitor::OsMonitorConfig;
use dreamvm_term::RegionSetTermBuildRejection;
use erly_etf::{EtfFloat, Term as EtfTerm};
use erly_symbols::Atom;
use num_bigint::{BigInt, Sign};
use num_traits::{One, Zero};

use crate::disksup::{self, DiskUsage};
use crate::proc;
use crate::util::{self, UtilCpus, UtilDesc, UtilResult, UtilValue};

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

/// Intern an atom term. Atom names here are fixed ASCII proplist keys.
fn atom(name: &'static str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("os_mon atom is valid ASCII"))
}

/// Intern an atom term from a runtime `&str` (the `util_state()` names, which
/// are a fixed ASCII set). Falls back to a `badarg`-shaped atom only on
/// non-ASCII, which the state names never are.
fn atom_dyn(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("os_mon state atom is valid ASCII"))
}

fn integer_term(value: i64) -> EtfTerm {
    if value >= 0 {
        u128_integer_term(value as u128)
    } else if let Ok(integer) = i32::try_from(value) {
        EtfTerm::Integer(integer)
    } else {
        let magnitude = value.unsigned_abs();
        let bytes = magnitude.to_le_bytes();
        let used = bytes
            .iter()
            .rposition(|byte| *byte != 0)
            .map_or(0, |index| index + 1);
        EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: bytes[..used].to_vec(),
        })
    }
}

fn u128_integer_term(value: u128) -> EtfTerm {
    if let Ok(small) = u8::try_from(value) {
        EtfTerm::SmallInteger(small)
    } else if let Ok(integer) = i32::try_from(value) {
        EtfTerm::Integer(integer)
    } else {
        let bytes = value.to_le_bytes();
        let used = bytes
            .iter()
            .rposition(|byte| *byte != 0)
            .map_or(0, |index| index + 1);
        EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: bytes[..used].to_vec(),
        })
    }
}

fn float_term(value: f64) -> EtfTerm {
    EtfTerm::Float(EtfFloat::try_from(value).expect("os_mon sample is finite"))
}

/// Build an Erlang string (a list of byte-sized integer codepoints), matching
/// disksup's `Id`/`MntOn` strings (`disksup.erl` returns the `df` mount path as
/// a list-string). DREAM stores Erlang strings as cons lists of small ints.
fn string_term(s: &str) -> EtfTerm {
    list_of(s.bytes().map(EtfTerm::SmallInteger).collect())
}

/// kB (as `/proc/meminfo` reports) converted to bytes, matching `memsup`'s
/// `value * pagesize` with `pagesize = 1024`.
fn kb_to_bytes(kb: u64) -> i64 {
    // /proc values fit comfortably in i64 after the *1024 scale on any real
    // host (max ~9.2 EiB); saturate defensively rather than panic.
    (kb as i128 * 1024).min(i64::MAX as i128) as i64
}

/// Build a `{Key, Bytes}` proplist pair term.
fn mem_pair(key: &'static str, kb: u128) -> EtfTerm {
    let bytes = kb.saturating_mul(1024);
    EtfTerm::Tuple(vec![atom(key), u128_integer_term(bytes)])
}

/// Build a proper list term from a vector of element terms.
fn list_of(elems: Vec<EtfTerm>) -> EtfTerm {
    if elems.is_empty() {
        EtfTerm::Nil
    } else {
        EtfTerm::List {
            elements: elems,
            tail: Box::new(EtfTerm::Nil),
        }
    }
}

fn integer(term: &EtfTerm) -> Option<BigInt> {
    match term {
        EtfTerm::SmallInteger(value) => Some(BigInt::from(*value)),
        EtfTerm::Integer(value) => Some(BigInt::from(*value)),
        EtfTerm::BigInt(value) => {
            let sign = if value.sign == erly_etf::Sign::Negative {
                Sign::Minus
            } else {
                Sign::Plus
            };
            Some(BigInt::from_bytes_le(sign, &value.digits))
        }
        _ => None,
    }
}

fn positive_integer_scaled(term: &EtfTerm, scale: i64) -> Option<BigInt> {
    let value = integer(term)?;
    if value <= BigInt::zero() {
        return None;
    }
    Some(value * scale)
}

fn ratio(term: &EtfTerm) -> Option<f64> {
    let value = match term {
        EtfTerm::SmallInteger(value) => f64::from(*value),
        EtfTerm::Integer(value) => f64::from(*value),
        EtfTerm::BigInt(_) if integer(term)?.is_zero() => 0.0,
        EtfTerm::BigInt(_) if integer(term)?.is_one() => 1.0,
        EtfTerm::BigInt(_) => return None,
        EtfTerm::Float(value) => value.value(),
        _ => return None,
    };
    value
        .is_finite()
        .then_some(value)
        .filter(|v| (0.0..=1.0).contains(v))
}

fn time_unit_hz(unit: &EtfTerm) -> Option<BigInt> {
    match unit {
        EtfTerm::Atom(atom) => match atom.as_str() {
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
fn disksup_interval_ms(term: &EtfTerm) -> Option<BigInt> {
    if integer(term).is_some() {
        return positive_integer_scaled(term, 60_000);
    }
    let EtfTerm::Tuple(items) = term else {
        return None;
    };
    let [unit, time] = items.as_slice() else {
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

fn boolean(term: &EtfTerm) -> Option<bool> {
    match term {
        EtfTerm::Atom(atom) if atom.as_str() == "true" => Some(true),
        EtfTerm::Atom(atom) if atom.as_str() == "false" => Some(false),
        _ => None,
    }
}

/// Raw `os_mon` application-environment values visible to the native service.
#[derive(Default)]
pub struct OsMonitorEnv {
    /// `start_cpu_sup` application value.
    pub start_cpu_sup: Option<EtfTerm>,
    /// `start_memsup` application value.
    pub start_memsup: Option<EtfTerm>,
    /// `start_disksup` application value.
    pub start_disksup: Option<EtfTerm>,
    /// `memory_check_interval` application value.
    pub memory_check_interval: Option<EtfTerm>,
    /// `memsup_helper_timeout` application value.
    pub memsup_helper_timeout: Option<EtfTerm>,
    /// `system_memory_high_watermark` application value.
    pub system_memory_high_watermark: Option<EtfTerm>,
    /// `process_memory_high_watermark` application value.
    pub process_memory_high_watermark: Option<EtfTerm>,
    /// `memsup_system_only` application value.
    pub memsup_system_only: Option<EtfTerm>,
    /// `disk_space_check_interval` application value.
    pub disk_space_check_interval: Option<EtfTerm>,
    /// `disk_almost_full_threshold` application value.
    pub disk_almost_full_threshold: Option<EtfTerm>,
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

// ===========================================================================
// memsup -- system memory (O-3)
// ===========================================================================

/// Read and shape the current extended system-memory sample.
pub fn memsup_system_memory_data() -> EtfTerm {
    let Some(mi) = read_meminfo_opt() else {
        return EtfTerm::Nil;
    };
    let mut pairs = Vec::with_capacity(8);
    if let Some(v) = mi.total {
        pairs.push(mem_pair("total_memory", u128::from(v)));
    }
    if let Some(v) = mi.free {
        pairs.push(mem_pair("free_memory", u128::from(v)));
    }
    if let Some(v) = mi.available {
        pairs.push(mem_pair("available_memory", u128::from(v)));
    }
    if let Some(v) = mi.buffers {
        pairs.push(mem_pair("buffered_memory", u128::from(v)));
    }
    // cached_memory = Cached + SReclaimable (both tags fold to one atom). If
    // only one is present, emit that one; OTP sums equal keys.
    match (mi.cached, mi.sreclaimable) {
        (Some(c), Some(s)) => pairs.push(mem_pair("cached_memory", u128::from(c) + u128::from(s))),
        (Some(c), None) => pairs.push(mem_pair("cached_memory", u128::from(c))),
        (None, Some(s)) => pairs.push(mem_pair("cached_memory", u128::from(s))),
        (None, None) => {}
    }
    if let Some(v) = mi.swap_total {
        pairs.push(mem_pair("total_swap", u128::from(v)));
    }
    if let Some(v) = mi.swap_free {
        pairs.push(mem_pair("free_swap", u128::from(v)));
    }
    // system_total_memory repeats MemTotal on Linux (memsup.c emits
    // MEM_SYSTEM_TOTAL = me.total).
    if let Some(v) = mi.total {
        pairs.push(mem_pair("system_total_memory", u128::from(v)));
    }
    list_of(pairs)
}

/// The `{Total, Allocated}` byte pair from `/proc/meminfo`, matching
/// `memsup`'s `get_basic_mem`: `Total = MemTotal*1024`,
/// `Allocated = (MemTotal - MemAvailable)*1024` (or `- MemFree` fallback).
/// Returns `None` when `/proc/meminfo` cannot be read.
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

/// Build the `memsup:get_memory_data/0` result `{Total, Allocated, Worst}`
/// with a caller-supplied `Worst` element (`memsup`'s `get_basic_mem` totals;
/// the `Worst` scan lives outside this helper and is supplied by the native
/// memsup worker). On a `/proc` read failure returns
/// `{0, 0, undefined}` regardless of `worst`.
///
/// OTP's `Worst` is `{WorstPid, Bytes}` (the live process holding the most
/// memory) unless `memsup_system_only=true`, when it is the atom `undefined`.
/// The worker supplies either value after consulting this VM's config and
/// scheduler resident state.
pub fn memsup_memory_data_tuple(worst: EtfTerm) -> EtfTerm {
    match memory_total_alloc_bytes() {
        Some((total, alloc)) => {
            EtfTerm::Tuple(vec![integer_term(total), integer_term(alloc), worst])
        }
        None => EtfTerm::Tuple(vec![integer_term(0), integer_term(0), atom("undefined")]),
    }
}

// ===========================================================================
// os_mon -- native service supervisor bridge (O-6)
// ===========================================================================

/// `os_mon:init([]) -> {ok, {SupFlags, ChildSpecs}}` is the supervisor
/// callback OTP's `os_mon:start/2` invokes via
/// `supervisor:start_link({local, os_mon_sup}, os_mon, [])`.
///
/// On unmodified OTP/Linux this returns child specs for the `cpu_sup`,
/// `disksup`, and `memsup` gen_servers. Each child's `init/1` opens an os_mon
/// C port: `cpu_sup` spawns the `cpu_sup` port program, `memsup` the
/// `memsup` port program, and `disksup` does
/// `open_port({spawn, "sh -s disksup 2>&1"}, [stream])` via
/// `disksup:start_portprogram/0`. DREAM ships none of those ports, so every
/// child `init/1` crashes (`disksup` raises `badarg` on the port open), and
/// `os_mon:start/2` fails with `{shutdown, {failed_to_start_child, ...}}`.
///
/// DREAM replaces those port-backed workers with native Rust gen_servers. The
/// child specs use `dreamvm:spawn_native/3`, retain the familiar registered
/// names, and remain ordinary permanent children of `os_mon_sup`. The
/// enabled set follows `start_disksup`, `start_memsup`, and `start_cpu_sup`
/// from the application environment; their Linux defaults are all `true`.
///
/// The single argument is the supervisor init argument `[]` that
/// `os_mon:start/2` passes, so there is no callback-specific data to decode
/// here.
#[dreamvm_bif_macro::bif(module = "os_mon", name = "init", arity = 1, cost = 1)]
pub fn bif_os_mon_init_1<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let valid = args.with_term_ref(0, |value| value.is_nil());
    match valid {
        Ok(true) => {}
        Ok(false) => return selected_raise(call, ExceptionSpec::FunctionClause),
        Err(_) => return selected_raise(call, ExceptionSpec::RustPanic),
    }
    let enabled = dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
        (
            state.start_disksup(),
            state.start_memsup(),
            state.start_cpu_sup(),
        )
    });
    call.return_built(args, &[], move |builder| {
        let one_for_one = builder.atom(Atom::known("one_for_one"))?;
        let four = builder.small(4)?;
        let hour = builder.small(3600)?;
        let flags = builder.tuple(&[one_for_one, four, hour])?;
        let mut children = builder.nil()?;
        // Cons in reverse so the published order matches OTP's disksup,
        // memsup, cpu_sup child order.
        for (is_enabled, service, native_type) in [
            (enabled.2, "cpu_sup", "dreamvm_os_mon_cpu_sup"),
            (enabled.1, "memsup", "dreamvm_os_mon_memsup"),
            (enabled.0, "disksup", "dreamvm_os_mon_disksup"),
        ] {
            if is_enabled {
                let child = native_os_mon_child(builder, service, native_type)?;
                children = builder.cons(child, children)?;
            }
        }
        let supervisor = builder.tuple(&[flags, children])?;
        let ok = builder.atom(Atom::known("ok"))?;
        let result = builder.tuple(&[ok, supervisor])?;
        builder.select(result)
    })
    .unwrap_or_else(|_| selected_raise(call, ExceptionSpec::SystemLimit))
}

fn native_os_mon_child<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    service: &'static str,
    native_type: &'static str,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let service_atom = Atom::known(service);
    let native_atom = builder.atom(Atom::known(native_type))?;
    let nil = builder.nil()?;
    let name = builder.atom(service_atom.clone())?;
    let start_args = build_list(builder, &[native_atom, nil, name])?;
    let dreamvm = builder.atom(Atom::known("dreamvm"))?;
    let spawn_native = builder.atom(Atom::known("spawn_native"))?;
    let start = builder.tuple(&[dreamvm, spawn_native, start_args])?;
    let service_name = builder.atom(service_atom.clone())?;
    let permanent = builder.atom(Atom::known("permanent"))?;
    let timeout = builder.small(2_000)?;
    let worker = builder.atom(Atom::known("worker"))?;
    let module = builder.atom(service_atom)?;
    let modules = build_list(builder, &[module])?;
    builder.tuple(&[service_name, start, permanent, timeout, worker, modules])
}

fn build_list<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    values: &[NativeBuilt<'build>],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for value in values.iter().rev() {
        list = builder.cons(*value, list)?;
    }
    Ok(list)
}

fn selected_raise<'call>(
    call: &mut NativeCall<'call>,
    reason: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("os_mon lexical rejection leaves one exception terminal available")
}

/// `os_mon:stop/1` marks the native configuration service inactive.
#[dreamvm_bif_macro::bif(module = "os_mon", name = "stop", arity = 1, cost = 1)]
pub fn bif_os_mon_stop_1<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let terminal = match call.return_atom(args, Atom::known("ok")) {
        Ok(terminal) => terminal,
        Err(_) => return selected_raise(call, ExceptionSpec::SystemLimit),
    };
    dreamvm_resources::vm_settings::with_current_os_monitor(|state| state.stop_config());
    terminal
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

/// Build a `util_value()` term: either a bare percentage float (`Summed`) or
/// a `[{State, Share}]` proplist (`Detailed`), matching `cpu_sup`'s
/// `cpu_util_rel/3`.
fn util_value_term(v: &UtilValue) -> EtfTerm {
    match v {
        UtilValue::Summed(pct) => float_term(*pct),
        UtilValue::Detailed(shares) => list_of(
            shares
                .iter()
                .map(|s| EtfTerm::Tuple(vec![atom_dyn(s.state), float_term(s.share)]))
                .collect(),
        ),
    }
}

/// Build a `util_desc() = {Cpus, Busy, NonBusy, []}` term (the `util_desc/0`
/// type from `cpu_sup`). `Cpus` is `all` or the CPU index.
fn util_desc_term(d: &UtilDesc) -> EtfTerm {
    let cpus = match &d.cpu {
        UtilCpus::All => atom("all"),
        UtilCpus::Many(ids) => list_of(ids.iter().map(|id| integer_term(*id as i64)).collect()),
        UtilCpus::One(id) => integer_term(*id as i64),
    };
    EtfTerm::Tuple(vec![
        cpus,
        util_value_term(&d.busy),
        util_value_term(&d.non_busy),
        EtfTerm::Nil,
    ])
}

/// OTP's `dummy_reply({?util,_,_}) = {all, 0, 0, []}`.
fn util_dummy() -> EtfTerm {
    EtfTerm::Tuple(vec![
        atom("all"),
        integer_term(0),
        integer_term(0),
        EtfTerm::Nil,
    ])
}

/// Parse `util/1`'s option list (a proper list of `detailed` / `per_cpu`
/// atoms) into `(detailed, per_cpu)`. Any other element is `badarg`,
/// matching `cpu_sup:util/1`'s `lists:foldl` that returns `badarg` on an
/// unrecognised option. A non-list argument is also `badarg`.
fn parse_util_opts(opts: &EtfTerm) -> Result<(bool, bool), OsMonOptionError> {
    let mut detailed = false;
    let mut per_cpu = false;
    let items = match opts {
        EtfTerm::Nil => return Ok((detailed, per_cpu)),
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => elements,
        _ => return Err(OsMonOptionError::Badarg),
    };
    for item in items {
        match item {
            EtfTerm::Atom(a) if a.as_str() == "detailed" => detailed = true,
            EtfTerm::Atom(a) if a.as_str() == "per_cpu" => per_cpu = true,
            _ => return Err(OsMonOptionError::Badarg),
        }
    }
    Ok((detailed, per_cpu))
}

/// Invalid `cpu_sup:util/1` option list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OsMonOptionError {
    /// The option list is improper or contains an unsupported value.
    Badarg,
}

/// Turn a [`UtilResult`] into the term `util/1` returns: a single `util_desc()`
/// (bare / detailed) or a list of them (`per_cpu`).
fn util_result_term(r: &UtilResult) -> EtfTerm {
    match r {
        UtilResult::One(d) => util_desc_term(d),
        UtilResult::PerCpu(ds) => list_of(ds.iter().map(util_desc_term).collect()),
    }
}

/// Run `cpu_sup:util/0,1` against a calling process's previous sample.
///
/// The native `cpu_sup` worker keeps the caller's sample and uses this helper
/// to match OTP's per-calling-process delta window.
#[doc(hidden)]
pub fn cpu_sup_util_for_process(
    opts: Option<&EtfTerm>,
    previous: &mut std::sync::Arc<[crate::CpuStat]>,
) -> Result<EtfTerm, OsMonOptionError> {
    let (detailed, per_cpu) = match opts {
        Some(opts) => parse_util_opts(opts)?,
        None => (false, false),
    };
    match util::sample_with_previous(previous, detailed, per_cpu) {
        Some(UtilResult::One(d)) if opts.is_none() => Ok(util_value_term(&d.busy)),
        Some(result) => Ok(util_result_term(&result)),
        None if opts.is_none() => Ok(integer_term(0)),
        None => Ok(util_dummy()),
    }
}

// ===========================================================================
// disksup -- local disk usage (O-5)
// ===========================================================================

/// Build the `get_disk_data` 3-tuple `{Id, KiBTotal, Capacity}`.
fn disk_data_tuple(u: &DiskUsage) -> EtfTerm {
    EtfTerm::Tuple(vec![
        string_term(&u.id),
        u128_integer_term(u.total_kib),
        integer_term(u.capacity as i64),
    ])
}

/// Build the `get_disk_info` 4-tuple `{Id, KiBTotal, KiBAvailable, Capacity}`
/// (OTP 26+).
fn disk_info_tuple(u: &DiskUsage) -> EtfTerm {
    EtfTerm::Tuple(vec![
        string_term(&u.id),
        u128_integer_term(u.total_kib),
        u128_integer_term(u.available_kib),
        integer_term(u.capacity as i64),
    ])
}

/// Read local filesystems and shape the cached `disksup` data value.
pub fn disksup_disk_data() -> EtfTerm {
    let disks = disksup::enumerate_local_disks();
    disksup_disk_data_from(&disks)
}

/// Shape cached disk data from an already collected filesystem sample.
pub fn disksup_disk_data_from(disks: &[DiskUsage]) -> EtfTerm {
    if disks.is_empty() {
        // dummy_reply(get_disk_data) = [{"none", 0, 0}].
        return list_of(vec![EtfTerm::Tuple(vec![
            string_term("none"),
            integer_term(0),
            integer_term(0),
        ])]);
    }
    list_of(disks.iter().map(disk_data_tuple).collect())
}

/// Read local filesystems and shape the immediate `get_disk_info/0` value.
pub fn disksup_disk_info() -> EtfTerm {
    let disks = disksup::enumerate_local_disks();
    disksup_disk_info_from(&disks)
}

/// Shape immediate disk info from an already collected filesystem sample.
pub fn disksup_disk_info_from(disks: &[DiskUsage]) -> EtfTerm {
    if disks.is_empty() {
        return list_of(vec![EtfTerm::Tuple(vec![
            string_term("none"),
            integer_term(0),
            integer_term(0),
            integer_term(0),
        ])]);
    }
    list_of(disks.iter().map(disk_info_tuple).collect())
}

/// Shape the immediate `get_disk_info/1` value for one filesystem path.
pub fn disksup_disk_info_path(path: &str) -> EtfTerm {
    let usage = disksup::statvfs_usage(path).ok();
    disksup_disk_info_path_from(path, usage.as_ref())
}

/// Shape one path's disk info from an already completed `statvfs` call.
pub fn disksup_disk_info_path_from(path: &str, usage: Option<&DiskUsage>) -> EtfTerm {
    match usage {
        Some(usage) => list_of(vec![disk_info_tuple(usage)]),
        None => list_of(vec![EtfTerm::Tuple(vec![
            string_term(path),
            integer_term(0),
            integer_term(0),
            integer_term(0),
        ])]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_environment_uses_otp_units_and_defaults() {
        let config = config_from_env(OsMonitorEnv {
            start_cpu_sup: Some(atom("false")),
            memory_check_interval: Some(integer_term(3)),
            system_memory_high_watermark: Some(float_term(0.429)),
            disk_space_check_interval: Some(EtfTerm::Tuple(vec![atom("second"), integer_term(9)])),
            disk_almost_full_threshold: Some(float_term(0.275)),
            ..OsMonitorEnv::default()
        });
        assert!(!config.start_cpu_sup);
        assert_eq!(config.memsup_check_interval_ms.to_string(), "180000");
        assert_eq!(config.sysmem_high_watermark, 0.429);
        assert_eq!(config.disksup_check_interval_ms.to_string(), "9000");
        assert_eq!(config.disksup_almost_full_percent, 28);

        let defaults = config_from_env(OsMonitorEnv {
            memory_check_interval: Some(integer_term(0)),
            disk_almost_full_threshold: Some(float_term(1.1)),
            ..OsMonitorEnv::default()
        });
        assert_eq!(defaults.memsup_check_interval_ms.to_string(), "60000");
        assert_eq!(defaults.disksup_almost_full_percent, 80);
    }

    #[test]
    fn metric_values_keep_exact_bignums() {
        let kib = u128::from(u64::MAX) * 2;
        let cached = mem_pair("cached_memory", kib);
        let EtfTerm::Tuple(pair) = &cached else {
            panic!("memory pair is a tuple");
        };
        assert_eq!(integer(&pair[1]), Some(BigInt::from(kib) * 1024_u16));

        let disk = DiskUsage {
            id: "/huge".to_string(),
            total_kib: kib,
            available_kib: u128::from(u64::MAX) + 1,
            capacity: 50,
        };
        let info = disk_info_tuple(&disk);
        let EtfTerm::Tuple(fields) = &info else {
            panic!("disk info is a tuple");
        };
        assert_eq!(integer(&fields[1]), Some(BigInt::from(disk.total_kib)));
        assert_eq!(integer(&fields[2]), Some(BigInt::from(disk.available_kib)));
    }

    #[test]
    fn cpu_util_options_require_a_proper_known_list() {
        let options = list_of(vec![atom("detailed"), atom("per_cpu")]);
        assert_eq!(parse_util_opts(&options), Ok((true, true)));
        assert_eq!(
            parse_util_opts(&atom("unknown")),
            Err(OsMonOptionError::Badarg)
        );
        let improper = EtfTerm::List {
            elements: vec![atom("detailed")],
            tail: Box::new(atom("tail")),
        };
        assert_eq!(parse_util_opts(&improper), Err(OsMonOptionError::Badarg));
    }
}
