//! DREAM Rustler 0.37.4 compatibility oracle shared across stock OTP and statically linked DREAM.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

use rustler::nif;
use rustler::{
    Atom, Binary, Decoder, Encoder, ErlOption, ListIterator, LocalPid, MapIterator, NewBinary,
    OwnedBinary, Reference,
};
use rustler_logger::{info, log_to_elixir};

rustler::atoms! {
    ready,
    custom_trace,
    tracer_trace = "trace",
    tracer_discard = "discard",
    tracer_trace_status = "trace_status",
    tracer_call = "call",
    tracer_exception_from = "exception_from",
    tracer_remove = "remove",
    meta_emit,
    meta_remove,
    custom_meta,
    tracer_send = "send",
    tracer_ok = "ok",
    custom_status = "custom.status",
    resource_destructor,
    watched_buffer_closed,
    watched_buffer_down,
    untagged_signed,
    untagged_unsigned,
    untagged_text,
}

static LOAD_INFO: AtomicI64 = AtomicI64::new(i64::MIN);
static AUTO_REREGISTRATION_REJECTED: AtomicBool = AtomicBool::new(false);
static MANUAL_REGISTERED: AtomicBool = AtomicBool::new(false);
static LOAD_TIMESLICE_EXHAUSTED: AtomicBool = AtomicBool::new(false);
static LOAD_ETF_OK: AtomicBool = AtomicBool::new(false);
static LOAD_SERDE_OK: AtomicBool = AtomicBool::new(false);
static LOAD_REFERENCE_OK: AtomicBool = AtomicBool::new(false);
static LOAD_PROCESS_ENV_OK: AtomicBool = AtomicBool::new(false);
// 0 = callback not called, 1 = scheduler context, 2 = unmanaged context.
// A boolean could not distinguish an omitted callback from a false result.
static LOAD_THREAD_CONTEXT: AtomicUsize = AtomicUsize::new(0);
/// Destructor runs of [`GcCountedResource`], read back by `gc_counted_destroyed/0`.
static GC_COUNTED_DESTROYED: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename = "Elixir.PortedNif.SerdeProfile")]
struct SerdeProfile {
    name: String,
    scores: Vec<u64>,
    labels: std::collections::BTreeMap<String, u64>,
    note: Option<String>,
}

#[derive(Debug, PartialEq, Deserialize, Serialize)]
enum SerdeMode {
    Idle,
    Named(String),
    Pair(u8, u8),
    Detail { enabled: bool },
}

struct AutomaticResource;

#[rustler::resource_impl(name = "ported-nif-automatic")]
impl rustler::Resource for AutomaticResource {}

struct ManualResource;

#[rustler::resource_impl(register = false, name = "ported-nif-manual")]
impl rustler::Resource for ManualResource {}

struct CounterResource {
    value: AtomicI64,
    prefix: [u8; 2],
    bytes: Vec<u8>,
}

#[rustler::resource_impl(name = "ported-nif-counter")]
impl rustler::Resource for CounterResource {}

struct WrongResource;

#[rustler::resource_impl(name = "ported-nif-wrong")]
impl rustler::Resource for WrongResource {}

struct DestructorResource {
    receiver: LocalPid,
}

#[rustler::resource_impl(name = "ported-nif-destructor")]
impl rustler::Resource for DestructorResource {
    fn destructor(self, env: rustler::Env<'_>) {
        let scheduler_thread = rustler::thread::is_scheduler_thread();
        let reference_ok = env.make_ref().is_ref();
        let receiver_alive = self.receiver.is_alive(env);
        let direct_lookup = env
            .whereis_pid(self.receiver.clone())
            .is_some_and(|pid| pid == self.receiver);
        let name_lookup = Atom::from_str(env, "ported_nif_resource_destructor_receiver")
            .ok()
            .and_then(|name| env.whereis_pid(name))
            .is_some_and(|pid| pid == self.receiver);
        let etf_ok = env
            .binary_to_term(b"\x83d\0\x02ok")
            .and_then(|(term, consumed)| Atom::decode(term).ok().map(|atom| (atom, consumed)))
            .is_some_and(|(atom, consumed)| atom == rustler::types::atom::ok() && consumed == 6);
        let resource_etf_ok = callback_resource_etf_round_trip(env, 301);
        let _ = env.send(
            &self.receiver,
            (
                resource_destructor(),
                scheduler_thread,
                reference_ok,
                receiver_alive,
                direct_lookup,
                name_lookup,
                (etf_ok, resource_etf_ok),
            ),
        );
    }
}

/// A resource whose only observable effect is counting its destructor runs.
struct GcCountedResource;

#[rustler::resource_impl(name = "ported-nif-gc-counted")]
impl rustler::Resource for GcCountedResource {
    fn destructor(self, _env: rustler::Env<'_>) {
        GC_COUNTED_DESTROYED.fetch_add(1, Ordering::SeqCst);
    }
}

struct WatchedBuffer {
    value: AtomicI64,
    bytes: Box<[u8]>,
    receiver: LocalPid,
    active: Mutex<Option<rustler::Monitor>>,
    down_count: AtomicUsize,
}

#[rustler::resource_impl(name = "ported-nif-watched-buffer")]
impl rustler::Resource for WatchedBuffer {
    fn destructor(self, env: rustler::Env<'_>) {
        let _ = env.send(
            &self.receiver,
            (
                watched_buffer_closed(),
                self.value.load(Ordering::SeqCst),
                self.down_count.load(Ordering::SeqCst),
                rustler::thread::is_scheduler_thread(),
            ),
        );
    }

    fn down<'a>(&'a self, env: rustler::Env<'a>, pid: LocalPid, monitor: rustler::Monitor) {
        let matched = {
            let mut active = self.active.lock().expect("watched-buffer monitor");
            let matched = active.as_ref() == Some(&monitor);
            if matched {
                *active = None;
            }
            matched
        };
        let down_count = if matched {
            self.down_count.fetch_add(1, Ordering::SeqCst) + 1
        } else {
            self.down_count.load(Ordering::SeqCst)
        };
        let resource_etf_ok = callback_resource_etf_round_trip(env, 302);
        let _ = env.send(
            &self.receiver,
            (
                watched_buffer_down(),
                pid,
                matched,
                self.value.load(Ordering::SeqCst),
                down_count,
                rustler::thread::is_scheduler_thread(),
                resource_etf_ok,
            ),
        );
    }
}

struct UnregisteredResource;

impl rustler::Resource for UnregisteredResource {}

fn load(env: rustler::Env<'_>, load_info: rustler::Term<'_>) -> bool {
    let is_scheduler_thread = rustler::thread::is_scheduler_thread();
    LOAD_THREAD_CONTEXT.store(if is_scheduler_thread { 1 } else { 2 }, Ordering::Relaxed);
    let Ok(load_info) = i64::decode(load_info) else {
        return false;
    };
    LOAD_INFO.store(load_info, Ordering::Relaxed);
    let serde_init_ok = rustler::serde::to_term(env, Ok::<u64, String>(17))
        .and_then(rustler::serde::from_term::<Result<u64, String>>)
        .is_ok_and(|decoded| decoded == Ok(17));
    LOAD_SERDE_OK.store(serde_init_ok, Ordering::Relaxed);
    let first_reference = env.make_ref();
    let second_reference = env.make_ref();
    let reference_init_ok = first_reference.is_ref()
        && first_reference != second_reference
        && Reference::try_from(rustler::Term::from(first_reference))
            .is_ok_and(|decoded| decoded == first_reference);
    LOAD_REFERENCE_OK.store(reference_init_ok, Ordering::Relaxed);

    let caller = env.pid();
    let caller_codec_ok = caller
        .encode(env)
        .decode::<LocalPid>()
        .is_ok_and(|pid| pid == caller);
    let caller_alive = caller.clone().is_alive(env);
    let direct_lookup_ok = env
        .whereis_pid(caller.clone())
        .is_some_and(|pid| pid == caller && pid.is_alive(env));
    let application_controller = Atom::from_str(env, "application_controller")
        .ok()
        .and_then(|name| env.whereis_pid(name));
    let name_lookup_ok = application_controller.is_some_and(|pid| pid.is_alive(env));
    let atom_ok = Atom::from_str(env, "ported_nif_init_process_env")
        .and_then(|created| {
            Atom::try_from_bytes(env, b"ported_nif_init_process_env")
                .map(|existing| existing == Some(created))
        })
        .unwrap_or(false);
    let error_tuple_ok = env
        .error_tuple("init-process")
        .decode::<(Atom, String)>()
        .is_ok_and(|(tag, reason)| {
            tag == rustler::types::atom::error() && reason == "init-process"
        });
    let send_ok = env
        .send(&caller, ("ported_nif_init_process_env", 23_i64))
        .is_ok();
    let process_env_ok = caller_codec_ok
        && caller_alive
        && direct_lookup_ok
        && name_lookup_ok
        && atom_ok
        && error_tuple_ok
        && send_ok;
    LOAD_PROCESS_ENV_OK.store(process_env_ok, Ordering::Relaxed);

    // Rustler registers inventory resources before calling this function. OTP
    // treats an exact repeated CREATE as idempotent, while the register=false
    // type remains available for this explicit callback step.
    AUTO_REREGISTRATION_REJECTED.store(
        env.register::<AutomaticResource>().is_err(),
        Ordering::Relaxed,
    );
    let manual_registered = env.register::<ManualResource>().is_ok();
    MANUAL_REGISTERED.store(manual_registered, Ordering::Relaxed);
    LOAD_TIMESLICE_EXHAUSTED.store(
        rustler::schedule::consume_timeslice(env, 100),
        Ordering::Relaxed,
    );
    // This fixed-name initialization probe must remain valid when code reloads
    // in the same VM: atoms and committed export entries outlive the module
    // generation. The ordinary NIF probe below keeps the strict first-admission
    // check; init mode instead requires trusted decoding to preserve whatever
    // safe EXPORT_EXT visibility existed on entry.
    let load_etf_ok = etf_decode_checks(env, None, b"ported_nif_etf_init_novel_7f43b691", false)
        .1
        .into_iter()
        .all(|passed| passed);
    LOAD_ETF_OK.store(load_etf_ok, Ordering::Relaxed);
    let registration_and_thread_ok = manual_registered && is_scheduler_thread;
    registration_and_thread_ok
        && load_etf_ok
        && serde_init_ok
        && reference_init_ok
        && process_env_ok
}

#[rustler::nif]
fn init_report(env: rustler::Env<'_>) -> (i64, bool, bool, bool, i64, bool, (bool, bool)) {
    let load_conversions_ok =
        LOAD_SERDE_OK.load(Ordering::Relaxed) && LOAD_REFERENCE_OK.load(Ordering::Relaxed);
    let init_export = export_etf(
        b"ported_nif_etf_init_novel_7f43b691_export_module",
        b"ported_nif_etf_init_novel_7f43b691_export_function",
        3,
    );
    (
        LOAD_INFO.load(Ordering::Relaxed),
        AUTO_REREGISTRATION_REJECTED.load(Ordering::Relaxed),
        MANUAL_REGISTERED.load(Ordering::Relaxed),
        LOAD_TIMESLICE_EXHAUSTED.load(Ordering::Relaxed),
        LOAD_THREAD_CONTEXT.load(Ordering::Relaxed) as i64,
        LOAD_ETF_OK.load(Ordering::Relaxed),
        (
            load_conversions_ok && env.binary_to_term(&init_export).is_some(),
            LOAD_PROCESS_ENV_OK.load(Ordering::Relaxed),
        ),
    )
}

#[rustler::nif]
fn scheduler_thread_normal() -> bool {
    rustler::thread::is_scheduler_thread()
}

#[rustler::nif(schedule = "DirtyCpu")]
fn scheduler_thread_dirty_cpu() -> bool {
    rustler::thread::is_scheduler_thread()
}

#[rustler::nif(schedule = "DirtyIo")]
fn scheduler_thread_dirty_io() -> bool {
    rustler::thread::is_scheduler_thread()
}

#[rustler::nif(schedule = "DirtyCpu")]
fn scheduler_thread_dirty_child() -> (bool, bool) {
    let current = rustler::thread::is_scheduler_thread();
    let child = std::thread::spawn(rustler::thread::is_scheduler_thread)
        .join()
        .expect("scheduler-thread child query");
    (current, child)
}

// This NIF is wrapped by rustler_logger 0.4.3's unchanged proc macro. Its log
// path scopes the call Env, creates atom-keyed metadata, resolves and checks
// OTP's logger_proxy process, then sends the conventional Elixir log tuple.
// The fixture deliberately does not call rustler_logger::log_init(): that
// process-global panic-hook integration is a separate compatibility question.
#[log_to_elixir]
#[nif]
fn rustler_logger_emit(value: i64) -> bool {
    info!(
        "rustler_logger dependency ~p",
        value,
        component = "ported_nif"
    );
    true
}

#[rustler::nif]
fn resource_destructor_new(receiver: LocalPid) -> rustler::ResourceArc<DestructorResource> {
    rustler::ResourceArc::new(DestructorResource { receiver })
}

#[rustler::nif]
fn gc_counted_new() -> rustler::ResourceArc<GcCountedResource> {
    rustler::ResourceArc::new(GcCountedResource)
}

#[rustler::nif]
fn gc_counted_destroyed() -> usize {
    GC_COUNTED_DESTROYED.load(Ordering::SeqCst)
}

#[rustler::nif]
fn watched_buffer_unwatched<'a>(
    receiver: LocalPid,
    initial: i64,
    bytes: Binary<'a>,
) -> rustler::ResourceArc<WatchedBuffer> {
    new_watched_buffer(receiver, initial, bytes)
}

fn new_watched_buffer(
    receiver: LocalPid,
    initial: i64,
    bytes: Binary<'_>,
) -> rustler::ResourceArc<WatchedBuffer> {
    rustler::ResourceArc::new(WatchedBuffer {
        value: AtomicI64::new(initial),
        bytes: bytes.as_slice().into(),
        receiver,
        active: Mutex::new(None),
        down_count: AtomicUsize::new(0),
    })
}

#[rustler::nif]
fn watched_buffer_open<'a>(
    env: rustler::Env<'a>,
    receiver: LocalPid,
    target: LocalPid,
    initial: i64,
    bytes: Binary<'a>,
) -> rustler::NifResult<rustler::ResourceArc<WatchedBuffer>> {
    let resource = new_watched_buffer(receiver, initial, bytes);
    let mut active = resource.active.lock().expect("watched-buffer monitor");
    let monitor = env
        .monitor(&resource, &target)
        .ok_or(rustler::Error::BadArg)?;
    *active = Some(monitor);
    drop(active);
    Ok(resource)
}

#[rustler::nif]
fn watched_buffer_add(resource: &WatchedBuffer, amount: i64) -> i64 {
    resource.value.fetch_add(amount, Ordering::SeqCst) + amount
}

#[rustler::nif]
fn watched_buffer_snapshot(resource: &WatchedBuffer) -> (i64, usize, bool) {
    (
        resource.value.load(Ordering::SeqCst),
        resource.down_count.load(Ordering::SeqCst),
        resource
            .active
            .lock()
            .expect("watched-buffer monitor")
            .is_some(),
    )
}

#[rustler::nif]
fn watched_buffer_allocation_geometry() -> (usize, usize, usize) {
    let userdata = std::mem::size_of::<WatchedBuffer>() + std::mem::align_of::<WatchedBuffer>();
    // Qualify the normal OTP profile on targets whose monitor geometry is
    // known here. Other targets still check that the size survives demonitor.
    let (alignment, trailer) = if cfg!(all(
        target_os = "linux",
        target_env = "gnu",
        target_arch = "x86_64"
    )) {
        (8, 64)
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        (16, 96)
    } else {
        (0, 0)
    };
    (userdata, alignment, trailer)
}

#[rustler::nif]
fn watched_buffer_bytes<'a>(
    env: rustler::Env<'a>,
    resource: rustler::ResourceArc<WatchedBuffer>,
) -> Binary<'a> {
    resource.make_binary(env, |resource| &resource.bytes)
}

#[rustler::nif]
fn watched_buffer_watch(
    env: rustler::Env<'_>,
    resource: rustler::ResourceArc<WatchedBuffer>,
    target: LocalPid,
) -> bool {
    let mut active = resource.active.lock().expect("watched-buffer monitor");
    if active.is_some() {
        return false;
    }
    let Some(monitor) = env.monitor(&resource, &target) else {
        return false;
    };
    *active = Some(monitor);
    true
}

#[rustler::nif]
fn watched_buffer_cancel(
    env: rustler::Env<'_>,
    resource: rustler::ResourceArc<WatchedBuffer>,
) -> bool {
    let mut active = resource.active.lock().expect("watched-buffer monitor");
    let Some(monitor) = active.as_ref().copied() else {
        return false;
    };
    if env.demonitor(&resource, &monitor) {
        *active = None;
        true
    } else {
        false
    }
}

#[rustler::nif]
fn resource_new(value: i64) -> rustler::ResourceArc<CounterResource> {
    rustler::ResourceArc::new(counter_resource(value))
}

fn counter_resource(value: i64) -> CounterResource {
    CounterResource {
        value: AtomicI64::new(value),
        prefix: [1, 2],
        bytes: (0..192).map(|byte| byte as u8).collect(),
    }
}

fn callback_resource_etf_round_trip(env: rustler::Env<'_>, value: i64) -> bool {
    let resource = rustler::ResourceArc::new(counter_resource(value));
    let external = resource.clone().encode(env).to_binary();
    decode_counter_resource_etf(env, external.as_slice()).is_ok_and(|decoded| decoded == value)
}

fn decode_counter_resource_etf(env: rustler::Env<'_>, external: &[u8]) -> rustler::NifResult<i64> {
    let (term, consumed) = env.binary_to_term(external).ok_or(rustler::Error::BadArg)?;
    if consumed != external.len() {
        return Err(rustler::Error::BadArg);
    }
    let resource = rustler::ResourceArc::<CounterResource>::decode(term)?;
    Ok(resource.value.load(Ordering::SeqCst))
}

fn decode_counter_resource_etf_trusted(
    env: rustler::Env<'_>,
    external: &[u8],
) -> rustler::NifResult<i64> {
    // The fixture controls these bytes: they came from Term::to_binary or
    // erlang:term_to_binary in this same probe.
    let (term, consumed) =
        unsafe { env.binary_to_term_trusted(external) }.ok_or(rustler::Error::BadArg)?;
    if consumed != external.len() {
        return Err(rustler::Error::BadArg);
    }
    let resource = rustler::ResourceArc::<CounterResource>::decode(term)?;
    Ok(resource.value.load(Ordering::SeqCst))
}

fn decode_destructor_resource_etf(
    env: rustler::Env<'_>,
    external: &[u8],
) -> rustler::NifResult<(bool, bool)> {
    let (term, consumed) = env.binary_to_term(external).ok_or(rustler::Error::BadArg)?;
    if consumed != external.len() {
        return Err(rustler::Error::BadArg);
    }
    Ok((
        term.is_ref(),
        term.try_get_resource::<DestructorResource>().is_some(),
    ))
}

#[rustler::nif]
fn resource_etf_read(env: rustler::Env<'_>, external: Binary<'_>) -> rustler::NifResult<i64> {
    decode_counter_resource_etf(env, external.as_slice())
}

#[rustler::nif]
fn resource_etf_read_trusted(
    env: rustler::Env<'_>,
    external: Binary<'_>,
) -> rustler::NifResult<i64> {
    decode_counter_resource_etf_trusted(env, external.as_slice())
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_cpu_resource_etf_read(
    env: rustler::Env<'_>,
    external: Binary<'_>,
) -> rustler::NifResult<i64> {
    decode_counter_resource_etf(env, external.as_slice())
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_io_resource_etf_read(
    env: rustler::Env<'_>,
    external: Binary<'_>,
) -> rustler::NifResult<i64> {
    decode_counter_resource_etf(env, external.as_slice())
}

#[rustler::nif]
fn resource_etf_round_trip(
    env: rustler::Env<'_>,
    resource: rustler::ResourceArc<CounterResource>,
) -> rustler::NifResult<i64> {
    let external = resource.encode(env).to_binary();
    decode_counter_resource_etf(env, external.as_slice())
}

#[rustler::nif]
fn resource_send_named(
    env: rustler::Env<'_>,
    name: rustler::Term<'_>,
    resource: rustler::ResourceArc<CounterResource>,
) -> bool {
    env.whereis_pid(name)
        .is_some_and(|pid| env.send(&pid, resource).is_ok())
}

#[rustler::nif]
fn destructor_resource_etf_shape(
    env: rustler::Env<'_>,
    external: Binary<'_>,
) -> rustler::NifResult<(bool, bool)> {
    decode_destructor_resource_etf(env, external.as_slice())
}

#[rustler::nif]
fn resource_from(value: i64) -> rustler::ResourceArc<CounterResource> {
    counter_resource(value).into()
}

#[rustler::nif]
fn resource_read_owned(resource: rustler::ResourceArc<CounterResource>) -> i64 {
    resource.value.load(Ordering::SeqCst)
}

#[rustler::nif]
fn resource_read_borrowed(resource: &CounterResource) -> i64 {
    resource.value.load(Ordering::SeqCst)
}

#[rustler::nif]
fn resource_add_borrowed(resource: &CounterResource, amount: i64) -> i64 {
    resource.value.fetch_add(amount, Ordering::SeqCst) + amount
}

#[rustler::nif]
fn resource_echo(
    resource: rustler::ResourceArc<CounterResource>,
) -> rustler::ResourceArc<CounterResource> {
    resource
}

#[rustler::nif]
fn resource_binary<'a>(
    env: rustler::Env<'a>,
    resource: rustler::ResourceArc<CounterResource>,
) -> rustler::Binary<'a> {
    resource.make_binary(env, |resource| resource.bytes.as_slice())
}

#[rustler::nif]
fn resource_binary_windows<'a>(
    env: rustler::Env<'a>,
    resource: rustler::ResourceArc<CounterResource>,
) -> (
    rustler::Binary<'a>,
    rustler::Binary<'a>,
    rustler::Binary<'a>,
    rustler::Binary<'a>,
) {
    (
        resource.make_binary(env, |resource| &resource.prefix),
        resource.make_binary(env, |resource| &resource.bytes[17..82]),
        resource.make_binary(env, |_| b"static"),
        resource.make_binary(env, |resource| &resource.bytes[..0]),
    )
}

#[rustler::nif]
fn resource_binary_selector_panic<'a>(
    env: rustler::Env<'a>,
    resource: rustler::ResourceArc<CounterResource>,
) -> rustler::Binary<'a> {
    resource.make_binary(env, |_| panic!("resource binary selector panic"))
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_resource_new(value: i64) -> rustler::ResourceArc<CounterResource> {
    rustler::ResourceArc::new(counter_resource(value))
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_resource_read_owned(resource: rustler::ResourceArc<CounterResource>) -> i64 {
    resource.value.load(Ordering::SeqCst)
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_resource_read_borrowed(resource: &CounterResource) -> i64 {
    resource.value.load(Ordering::SeqCst)
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_resource_echo(
    resource: rustler::ResourceArc<CounterResource>,
) -> rustler::ResourceArc<CounterResource> {
    resource
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_resource_binary<'a>(
    env: rustler::Env<'a>,
    resource: rustler::ResourceArc<CounterResource>,
) -> rustler::Binary<'a> {
    resource.make_binary(env, |resource| resource.bytes.as_slice())
}

#[rustler::nif]
fn resource_clone_pair(
    resource: rustler::ResourceArc<CounterResource>,
) -> (
    rustler::ResourceArc<CounterResource>,
    rustler::ResourceArc<CounterResource>,
) {
    (resource.clone(), resource)
}

#[rustler::nif]
fn resource_shape(term: rustler::Term<'_>) -> (bool, bool, bool) {
    (
        term.is_ref(),
        term.get_type() == rustler::TermType::Ref,
        term.try_get_resource::<CounterResource>().is_some(),
    )
}

#[rustler::nif]
fn resource_wrong_type(_resource: rustler::ResourceArc<WrongResource>) -> bool {
    true
}

#[rustler::nif]
fn resource_unregistered() -> rustler::ResourceArc<UnregisteredResource> {
    rustler::ResourceArc::new(UnregisteredResource)
}

#[rustler::nif]
fn checksum(binary: Binary<'_>) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}

#[rustler::nif]
fn status(which: i64) -> Atom {
    if which == 0 { ready() } else { custom_status() }
}

#[rustler::nif]
fn echo_atom(a: Atom) -> Atom {
    a
}

// Fallible: `Ok` returns the doubled value; `Err(Error::Atom(_))` returns the
// bare atom, which is Rustler's return semantics rather than `{:error, atom}`.
#[rustler::nif]
fn classify(n: i64) -> rustler::NifResult<i64> {
    if n < 0 {
        Err(rustler::Error::Atom("negative"))
    } else {
        Ok(n * 2)
    }
}

// A dirty NIF: an ordinary Rustler body with a schedule flag and NO token
// parameter (Rustler dirty NIFs are not cancellable). Unchanged, it runs on
// both runtimes.
#[rustler::nif(schedule = "DirtyCpu")]
fn heavy_sum(values: Vec<i64>) -> i64 {
    values.iter().sum()
}

// A dirty-IO scalar NIF preserves last-option-wins scheduling and unchanged
// run-to-completion coverage. Later probes use the exact admitted VM
// capability for dirty Atom/Error results without changing this source.
#[rustler::nif(
    name = "discarded_dirty_io_triple",
    schedule = "Normal",
    schedule = "DirtyCpu",
    name = "dirty_io_triple",
    schedule = "DirtyIo"
)]
fn dirty_io_triple_impl(n: i64) -> i64 {
    n * 3
}

// The first supported call-scoped Env verb. A full normal timeslice reports
// exhaustion; OTP and DREAM both make the same request a no-op on dirty work.
#[rustler::nif]
fn consume_full_timeslice(env: rustler::Env<'_>) -> bool {
    rustler::schedule::consume_timeslice(env, 100)
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_consume_full_timeslice(env: rustler::Env<'_>) -> bool {
    rustler::schedule::consume_timeslice(env, 100)
}

// Dirty Rustler calls detach argv before leaving the scheduler, then restore
// one ordinary codec arena on the worker. Keep this source conventional: it is
// compiled unchanged by stock Rustler and by DREAM's compatibility shim.
struct DirtyBorrowed<'a>(&'a [u8]);

impl<'a> Decoder<'a> for DirtyBorrowed<'a> {
    fn decode(term: rustler::Term<'a>) -> rustler::NifResult<Self> {
        let binary: Binary<'a> = term.decode()?;
        Ok(Self(binary.as_slice()))
    }
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_semantic<'a>(
    env: rustler::Env<'a>,
    term: rustler::Term<'a>,
    binary: Binary<'a>,
    borrowed: DirtyBorrowed<'a>,
    reference: Reference<'a>,
    mode: u8,
) -> rustler::NifResult<rustler::Term<'a>> {
    match mode {
        0 => Ok((term, binary, borrowed.0.len(), reference).encode(env)),
        1 => Err(rustler::Error::BadArg),
        2 => Err(rustler::Error::RaiseTerm(Box::new(77_i64))),
        _ => panic!("dirty semantic panic"),
    }
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_serde_text(
    rustler::SerdeTerm(value): rustler::SerdeTerm<String>,
) -> rustler::SerdeTerm<String> {
    rustler::SerdeTerm(value.to_uppercase())
}

// A dirty call's exact-VM handoff is installed at the common native-dispatch boundary,
// not at one bytecode call opcode. The Elixir probe invokes this unchanged
// body through direct MFA, an external fun, apply/2, and apply/3.
#[allow(unsafe_code)]
#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_vm_values<'a>(
    env: rustler::Env<'a>,
    nested_atoms: Vec<Option<(Atom, Vec<Atom>)>>,
    safe_etf: Binary<'a>,
    trusted_etf: Binary<'a>,
    rustler::SerdeTerm(mode): rustler::SerdeTerm<SerdeMode>,
) -> rustler::NifResult<rustler::Term<'a>> {
    let (safe, safe_used) = env
        .binary_to_term(safe_etf.as_slice())
        .ok_or(rustler::Error::BadArg)?;
    let (trusted, trusted_used) = unsafe {
        env.binary_to_term_trusted(trusted_etf.as_slice())
            .ok_or(rustler::Error::BadArg)?
    };
    let trusted_is_safe_after = env.binary_to_term(trusted_etf.as_slice()).is_some();
    let reference = env.make_ref();

    Ok((
        (
            nested_atoms,
            safe,
            safe_used as u64,
            trusted,
            trusted_used as u64,
            trusted_is_safe_after,
            rustler::SerdeTerm(mode),
        ),
        reference,
    )
        .encode(env))
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_vm_error(mode: u8) -> rustler::Error {
    match mode {
        0 => rustler::Error::BadArg,
        1 => rustler::Error::Atom("dirty_vm_atom_error"),
        2 => rustler::Error::RaiseAtom("dirty_vm_raise_atom"),
        3 => rustler::Error::RaiseTerm(Box::new(91_i64)),
        _ => rustler::Error::Term(Box::new(92_i64)),
    }
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_vm_panic(env: rustler::Env<'_>) {
    let _admitted = Atom::from_str(env, "dirty_vm_panic_admitted")
        .expect("dirty VM capability admits a valid atom");
    let _reference = env.make_ref();
    panic!("dirty VM capability panic")
}

// Rustler exposes scheduler flags both at the crate root and through
// `schedule`; their integer values are part of the upstream compatibility
// surface even though `#[nif]` declarations spell the class as a string.
#[rustler::nif]
fn scheduler_flags() -> (isize, isize, isize) {
    (
        rustler::SchedulerFlags::Normal as isize,
        rustler::schedule::SchedulerFlags::DirtyCpu as isize,
        rustler::schedule::SchedulerFlags::DirtyIo as isize,
    )
}

// An arbitrary-precision integer (past the i64/u64 range). Doubling via
// addition is portable across `num_bigint` versions.
#[rustler::nif]
fn big_double(n: rustler::types::BigInt) -> rustler::types::BigInt {
    &n + &n
}

// Uses `Binary::make_subbinary` on a decoded binary and returns a scalar.
#[rustler::nif]
fn subrange_sum(binary: Binary<'_>, offset: usize, length: usize) -> rustler::NifResult<u64> {
    let sub = binary.make_subbinary(offset, length)?;
    Ok(sub.iter().map(|&b| u64::from(b)).sum())
}

// Returned separately from the byte-identical value corpus so the harness can
// compare backing retention as well as bytes with
// binary:referenced_byte_size/1.
#[rustler::nif]
fn make_subbinary<'a>(
    binary: Binary<'a>,
    offset: usize,
    length: usize,
) -> rustler::NifResult<Binary<'a>> {
    binary.make_subbinary(offset, length)
}

// Allocates a mutable owned binary, writes into it, returns it.
#[rustler::nif]
fn build_bytes(n: i64) -> OwnedBinary {
    let mut bin = OwnedBinary::new(n as usize).expect("allocation");
    for (i, byte) in bin.as_mut_slice().iter_mut().enumerate() {
        *byte = i as u8;
    }
    bin
}

// `NewBinary` keeps mutable bytes tied to this normal call. Consuming
// conversion freezes the buffer before either a Binary or Term is exposed.
// The zero-length case is valid on both Rustler and DREAM.
#[rustler::nif]
fn build_new_binaries<'a>(env: rustler::Env<'a>) -> (Binary<'a>, rustler::Term<'a>, Binary<'a>) {
    let mut binary = NewBinary::new(env, 4);
    binary.as_mut_slice().copy_from_slice(b"beXm");
    binary[2] = b'a';

    let mut term = rustler::types::binary::NewBinary::new(env, 4);
    term.copy_from_slice(b"term");

    let empty = NewBinary::new(env, 0);
    (binary.into(), term.into(), empty.into())
}

#[rustler::nif]
fn echo_pid(p: LocalPid) -> LocalPid {
    p
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_pid_queries(
    env: rustler::Env<'_>,
    caller: LocalPid,
    dead: LocalPid,
) -> (LocalPid, bool, bool) {
    (env.pid(), caller.clone().is_alive(env), dead.is_alive(env))
}

// Normal-process Env operations: caller identity/liveness, Latin-1 atom
// creation and existing-only lookup, atom term inspection, and the conventional
// error tuple. Clones are explicit so this same source also respects DREAM's
// owned, non-Copy Atom and LocalPid representation boundary.
#[rustler::nif]
fn env_atom_helpers<'a>(
    env: rustler::Env<'a>,
    caller: LocalPid,
) -> rustler::NifResult<(
    (bool, bool),
    (bool, String, bool, bool, bool),
    rustler::Term<'a>,
)> {
    let pid_matches = env.pid() == caller;
    let caller_alive = caller.clone().is_alive(env);
    let created = Atom::from_bytes(env, &[0xe9])?;
    let from_str = Atom::from_str(env, "é")?;
    let rendered = created.clone().to_term(env).atom_to_string()?;
    let missing = Atom::try_from_bytes(env, b"ported_nif_absent_atom_7f43b691")?.is_none();
    let existing = Atom::try_from_bytes(env, &[0xe9])? == Some(created.clone());
    let overlong_is_badarg = matches!(
        Atom::from_bytes(env, &[b'x'; 256]),
        Err(rustler::Error::BadArg)
    );

    Ok((
        (pid_matches, caller_alive),
        (
            created == from_str,
            rendered,
            missing,
            existing,
            overlong_is_badarg,
        ),
        env.error_tuple("reason"),
    ))
}

fn small_atom_etf(name: &[u8]) -> Vec<u8> {
    assert!(name.len() <= u8::MAX as usize);
    let mut data = vec![131, 119, name.len() as u8];
    data.extend_from_slice(name);
    data
}

fn export_etf(module: &[u8], function: &[u8], arity: u8) -> Vec<u8> {
    let mut data = vec![131, 113];
    data.extend_from_slice(&small_atom_etf(module)[1..]);
    data.extend_from_slice(&small_atom_etf(function)[1..]);
    data.extend_from_slice(&[97, arity]);
    data
}

fn export_etf_arity_256(module: &[u8], function: &[u8]) -> Vec<u8> {
    let mut data = vec![131, 113];
    data.extend_from_slice(&small_atom_etf(module)[1..]);
    data.extend_from_slice(&small_atom_etf(function)[1..]);
    data.extend_from_slice(&[98, 0, 0, 1, 0]);
    data
}

fn deep_unary_tuple_etf(depth: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(1 + depth * 2 + 2);
    data.push(131);
    for _ in 0..depth {
        data.extend_from_slice(&[104, 1]);
    }
    data.extend_from_slice(&[97, 42]);
    data
}

fn etf_decode_checks(
    env: rustler::Env<'_>,
    compressed: Option<&[u8]>,
    novel_name: &[u8],
    require_first_admission: bool,
) -> (usize, Vec<bool>) {
    let trailing = [131, 97, 42, 0];
    let known = small_atom_etf(b"ok");
    let novel = small_atom_etf(novel_name);
    let malformed = [131, 104, 2, 97, 1];
    let active = export_etf(b"erlang", b"length", 1);
    let mut novel_export_module = novel_name.to_vec();
    novel_export_module.extend_from_slice(b"_export_module");
    let mut novel_export_function = novel_name.to_vec();
    novel_export_function.extend_from_slice(b"_export_function");
    let novel_export_module_atom = small_atom_etf(&novel_export_module);
    let novel_export_function_atom = small_atom_etf(&novel_export_function);
    let novel_export = export_etf(&novel_export_module, &novel_export_function, 3);
    let wide_novel_export = export_etf_arity_256(&novel_export_module, &novel_export_function);
    let deep = deep_unary_tuple_etf(2_048);

    let trailing_result = env.binary_to_term(&trailing);
    let trailing_used = trailing_result.as_ref().map_or(0, |(_, used)| *used);
    let trailing_ok = trailing_result.and_then(|(term, _)| i64::decode(term).ok()) == Some(42);
    let safe_novel_visible_before = env.binary_to_term(&novel).is_some();
    let trusted_novel = unsafe { env.binary_to_term_trusted(&novel) }.is_some();
    let safe_novel_after = env.binary_to_term(&novel).is_some();
    // Admit both identities without creating an export stub. Safe EXPORT_EXT
    // must still require an active export, while trusted decoding may create
    // the inactive stub.
    let trusted_export_atoms = unsafe {
        env.binary_to_term_trusted(&novel_export_module_atom)
            .is_some()
            && env
                .binary_to_term_trusted(&novel_export_function_atom)
                .is_some()
    };

    let safe_export_visible_before = env.binary_to_term(&novel_export).is_some();
    let trusted_export = unsafe { env.binary_to_term_trusted(&novel_export) }.is_some();
    let trusted_wide_export = unsafe { env.binary_to_term_trusted(&wide_novel_export) }.is_some();
    let safe_export_visible_after = env.binary_to_term(&novel_export).is_some();
    let safe_export_visibility_ok = if require_first_admission {
        !safe_export_visible_before && !safe_export_visible_after
    } else {
        safe_export_visible_before == safe_export_visible_after
    };

    let mut checks = vec![
        trailing_ok,
        env.binary_to_term(&known).is_some(),
        !require_first_admission || !safe_novel_visible_before,
        trusted_novel,
        safe_novel_after,
        env.binary_to_term(&malformed).is_none(),
        unsafe { env.binary_to_term_trusted(&malformed) }.is_none(),
        env.binary_to_term(&active).is_some(),
        trusted_export_atoms,
        safe_export_visibility_ok,
        trusted_export && trusted_wide_export,
        safe_export_visibility_ok,
        env.binary_to_term(&deep).is_some(),
        unsafe { env.binary_to_term_trusted(&deep) }.is_some(),
    ];
    if let Some(compressed) = compressed {
        checks.push(env.binary_to_term(compressed).is_none());
        checks.push(unsafe { env.binary_to_term_trusted(compressed) }.is_none());
    }
    (trailing_used, checks)
}

#[rustler::nif]
fn rustler_etf_probe(env: rustler::Env<'_>, compressed: Binary<'_>) -> (usize, Vec<bool>) {
    etf_decode_checks(
        env,
        Some(compressed.as_slice()),
        b"ported_nif_etf_novel_7f43b691",
        true,
    )
}

// Rustler accepts any Encoder here. A term keeps the corpus focused on the
// observable split between direct local pids, registered atoms, and all other
// BEAM term shapes.
#[rustler::nif]
fn whereis_pid<'a>(env: rustler::Env<'a>, name_or_pid: rustler::Term<'a>) -> Option<LocalPid> {
    env.whereis_pid(name_or_pid)
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_whereis_pid<'a>(
    env: rustler::Env<'a>,
    name_or_pid: rustler::Term<'a>,
) -> Option<LocalPid> {
    env.whereis_pid(name_or_pid)
}

#[rustler::nif]
fn send_message<'a>(env: rustler::Env<'a>, pid: LocalPid, message: rustler::Term<'a>) -> bool {
    env.send(&pid, message).is_ok()
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_send_message<'a>(
    env: rustler::Env<'a>,
    pid: LocalPid,
    message: rustler::Term<'a>,
) -> bool {
    env.send(&pid, message).is_ok()
}

#[rustler::nif]
fn local_pid_order(left: LocalPid, right: LocalPid) -> i64 {
    match left.cmp(&right) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

#[rustler::nif]
fn echo_ref(r: Reference) -> Reference {
    r
}

fn reference_in_env<'source, 'destination>(
    reference: &Reference<'source>,
    env: rustler::Env<'destination>,
) -> Reference<'destination> {
    reference.in_env(env)
}

// `Reference<'a>` is Rustler's copyable term wrapper, not an owned reference
// identity. Create it through the ordinary process Env, exercise the exact
// Deref/From/TryFrom/in_env path, and let the Elixir corpus normalize the fresh
// runtime-specific value into portable observations.
#[rustler::nif]
fn make_reference<'a>(env: rustler::Env<'a>) -> rustler::NifResult<Reference<'a>> {
    let created = env.make_ref();
    let copied = created;
    let term: rustler::Term<'a> = reference_in_env(&copied, env).into();
    Reference::try_from(term)
}

fn term_in_env<'source, 'destination>(
    term: &rustler::Term<'source>,
    env: rustler::Env<'destination>,
) -> rustler::Term<'destination> {
    term.in_env(env)
}

// The same copyable call-scoped Term source runs against stock Rustler and
// DREAM's safe arena-backed handle. The cross-lifetime helper pins Rustler's
// public source shape. At runtime the argument and Env belong to one callback,
// so `in_env` exercises the same-arena fast path.
#[rustler::nif]
fn echo_term(term: rustler::Term<'_>) -> rustler::Term<'_> {
    let env = term.get_env();
    let copied = term;
    term_in_env(&copied, env)
}

// These leaf helpers are checked by a stock-Rustler versus unchanged-source
// DREAM-shim probe. They are intentionally separate from the three-way corpus:
// the hand-written DREAM port has no reason to emulate Rustler's VM-local
// internal hash, while the portable phash2 and ETF results are normalized by
// the Elixir probe against the corresponding BEAM operations.
struct CaptureU32(Option<u32>);

impl Hasher for CaptureU32 {
    fn finish(&self) -> u64 {
        u64::from(self.0.unwrap_or_default())
    }

    fn write(&mut self, _bytes: &[u8]) {
        panic!("Rustler Term::hash did not write a u32")
    }

    fn write_u32(&mut self, value: u32) {
        self.0 = Some(value);
    }
}

#[rustler::nif]
fn rustler_leaf_helpers<'a>(
    env: rustler::Env<'a>,
    term: rustler::Term<'a>,
) -> rustler::NifResult<rustler::Term<'a>> {
    let builtins = (
        (
            rustler::types::atom::nif_panicked(),
            rustler::types::atom::nil(),
            rustler::types::atom::undefined(),
            rustler::types::atom::ok(),
            rustler::types::atom::error(),
            rustler::types::atom::badarg(),
        ),
        (
            rustler::types::atom::false_(),
            rustler::types::atom::true_(),
            rustler::types::atom::__struct__(),
            rustler::types::atom::first(),
            rustler::types::atom::last(),
            rustler::types::atom::step(),
        ),
    );
    let ready_matches = ready() == term;
    let truthy = rustler::types::atom::is_truthy(term);

    let structure =
        rustler::types::elixir_struct::make_ex_struct(env, "Elixir.PortedNif.LeafStruct")?;
    let structure_name = rustler::types::elixir_struct::get_ex_struct_name(structure)?;
    let external = term.to_binary().release(env);
    let internal = term.hash_internal(29);
    let internal_repeat = internal == term.hash_internal(29);
    let mut captured = CaptureU32(None);
    term.hash(&mut captured);
    let hash_trait_matches = captured.0 == Some(term.hash_internal(0));

    Ok((
        (builtins, ready_matches, truthy, structure, structure_name),
        (
            external,
            internal_repeat,
            hash_trait_matches,
            term.hash_phash2(),
        ),
    )
        .encode(env))
}

#[rustler::nif]
fn rustler_elixir_struct_edges(env: rustler::Env<'_>) -> (bool, bool, bool, bool, bool) {
    let empty = rustler::Term::map_new(env);
    let non_atom_marker = empty
        .map_put(rustler::types::atom::__struct__(), 42_i64)
        .expect("empty map accepts one marker");
    (
        matches!(
            rustler::types::elixir_struct::get_ex_struct_name(42_i64.encode(env)),
            Err(rustler::Error::BadArg)
        ),
        matches!(
            rustler::types::elixir_struct::get_ex_struct_name(empty),
            Err(rustler::Error::BadArg)
        ),
        matches!(
            rustler::types::elixir_struct::get_ex_struct_name(non_atom_marker),
            Err(rustler::Error::BadArg)
        ),
        matches!(
            rustler::types::elixir_struct::make_ex_struct(env, "Elixir.λ"),
            Err(rustler::Error::BadArg)
        ),
        matches!(
            rustler::types::elixir_struct::make_ex_struct(env, &"x".repeat(256)),
            Err(rustler::Error::BadArg)
        ),
    )
}

mod evaluated_atoms {
    use super::*;

    static FIRST: AtomicUsize = AtomicUsize::new(0);
    static SECOND: AtomicUsize = AtomicUsize::new(0);

    rustler::atoms! {
        first_expression = {
            FIRST.fetch_add(1, Ordering::SeqCst);
            "first.expression"
        },
        second_expression = {
            SECOND.fetch_add(1, Ordering::SeqCst);
            "second.expression"
        },
    }

    pub fn report() -> (Atom, Atom, i64, i64) {
        let second = second_expression();
        let first = first_expression();
        (
            first,
            second,
            FIRST.load(Ordering::SeqCst) as i64,
            SECOND.load(Ordering::SeqCst) as i64,
        )
    }
}

mod invalid_atoms {
    use super::*;

    static BEFORE: AtomicUsize = AtomicUsize::new(0);
    static INVALID: AtomicUsize = AtomicUsize::new(0);
    static AFTER: AtomicUsize = AtomicUsize::new(0);

    rustler::atoms! {
        before = {
            BEFORE.fetch_add(1, Ordering::SeqCst);
            "before"
        },
        #[allow(dead_code)]
        invalid = {
            INVALID.fetch_add(1, Ordering::SeqCst);
            "λ"
        },
        #[allow(dead_code)]
        after = {
            AFTER.fetch_add(1, Ordering::SeqCst);
            "after"
        },
    }

    pub fn attempt() {
        let _ = before();
    }

    pub fn counts() -> (i64, i64, i64) {
        (
            BEFORE.load(Ordering::SeqCst) as i64,
            INVALID.load(Ordering::SeqCst) as i64,
            AFTER.load(Ordering::SeqCst) as i64,
        )
    }
}

#[rustler::nif]
fn evaluated_atoms_report() -> (Atom, Atom, i64, i64) {
    evaluated_atoms::report()
}

#[rustler::nif]
fn invalid_atoms_attempt() {
    invalid_atoms::attempt();
}

#[rustler::nif]
fn invalid_atoms_counts() -> (i64, i64, i64) {
    invalid_atoms::counts()
}

// Application codecs are the important seam: the macro must dispatch through
// Rustler's traits, not recognize a closed set of type spellings.
struct UserId(i64);

impl Encoder for UserId {
    fn encode<'a>(&self, env: rustler::Env<'a>) -> rustler::Term<'a> {
        self.0.encode(env)
    }
}

impl<'a> Decoder<'a> for UserId {
    fn decode(term: rustler::Term<'a>) -> rustler::NifResult<Self> {
        Ok(Self(i64::decode(term)?))
    }
}

#[rustler::nif]
fn custom_codec(value: UserId) -> UserId {
    UserId(value.0 + 1)
}

// Product-shape derives use the same source and BEAM representation on stock
// Rustler and DREAM's shim. The borrowed map also exercises the derive
// template's lifetime equality; the exception decoder deliberately accepts a
// matching struct map without requiring the `__exception__` marker that its
// encoder adds.
#[derive(rustler::NifMap)]
struct ProductMap<'a> {
    count: i64,
    label: &'a str,
}

#[derive(rustler::NifTuple)]
struct ProductTuple(i64, String);

#[derive(rustler::NifRecord)]
#[tag = "product_record"]
struct ProductRecord {
    count: i64,
    label: String,
}

#[derive(rustler::NifStruct)]
#[module = "PortedNif.DerivedStruct"]
struct ProductStruct {
    count: i64,
    label: String,
}

#[derive(rustler::NifException)]
#[module = "PortedNif.DerivedException"]
struct ProductException {
    message: String,
    code: i64,
}

#[rustler::nif]
fn derived_map_echo(value: ProductMap<'_>) -> ProductMap<'_> {
    value
}

#[rustler::nif]
fn derived_tuple_echo(value: ProductTuple) -> ProductTuple {
    value
}

#[rustler::nif]
fn derived_record_echo(value: ProductRecord) -> ProductRecord {
    value
}

#[rustler::nif]
fn derived_struct_echo(value: ProductStruct) -> ProductStruct {
    value
}

#[rustler::nif]
fn derived_exception_echo(value: ProductException) -> ProductException {
    value
}

// Enum derives cover Rustler's three sum-type representations. Tagged named
// maps deliberately receive an extra key in the shared corpus: decoding drops
// it and encoding rebuilds the declared shape. Untagged decoding is ordered,
// so a positive integer selects Signed before the also-compatible Unsigned.
#[derive(rustler::NifUnitEnum)]
enum ProductUnit {
    HttpReady,
    NeedsWork,
}

#[derive(rustler::NifTaggedEnum)]
enum ProductTagged {
    Idle,
    Pair(i64, String),
    Detail { code: i64, label: String },
    EmptyTuple(),
    EmptyMap {},
}

#[derive(rustler::NifUntaggedEnum)]
enum ProductUntagged {
    Signed(i64),
    Unsigned(u64),
    Text(String),
}

#[rustler::nif]
fn derived_unit_echo(value: ProductUnit) -> ProductUnit {
    value
}

#[rustler::nif]
fn derived_tagged_echo(value: ProductTagged) -> ProductTagged {
    value
}

#[rustler::nif]
fn derived_untagged_select(value: ProductUntagged) -> (Atom, ProductUntagged) {
    match value {
        ProductUntagged::Signed(inner) => (untagged_signed(), ProductUntagged::Signed(inner)),
        ProductUntagged::Unsigned(inner) => (untagged_unsigned(), ProductUntagged::Unsigned(inner)),
        ProductUntagged::Text(inner) => (untagged_text(), ProductUntagged::Text(inner)),
    }
}

type TermResult<'call> = rustler::NifResult<rustler::Term<'call>>;

#[rustler::nif]
fn alias_term(term: rustler::Term<'_>) -> TermResult<'_> {
    Ok(term)
}

#[rustler::nif]
fn error_badarg() -> rustler::Error {
    rustler::Error::BadArg
}

#[rustler::nif]
fn error_atom() -> rustler::Error {
    rustler::Error::Atom("semantic_atom")
}

#[rustler::nif]
fn error_raise_atom() -> rustler::Error {
    rustler::Error::RaiseAtom("semantic_raise")
}

#[rustler::nif]
fn error_raise_term() -> rustler::Error {
    rustler::Error::RaiseTerm(Box::new(77_i64))
}

#[rustler::nif]
fn error_term() -> rustler::Error {
    rustler::Error::Term(Box::new(88_i64))
}

#[rustler::nif]
fn selected_return(term: rustler::Term<'_>, fail: bool) -> rustler::Return<'_> {
    if fail {
        rustler::Return::Error(rustler::Error::Atom("selected_error"))
    } else {
        rustler::Return::Term(term)
    }
}

struct PanicDecode;

impl<'a> Decoder<'a> for PanicDecode {
    fn decode(_term: rustler::Term<'a>) -> rustler::NifResult<Self> {
        panic!("ported NIF decoder panic")
    }
}

#[rustler::nif]
fn panic_decode(_value: PanicDecode) -> i64 {
    0
}

struct PanicEncode;

impl Encoder for PanicEncode {
    fn encode<'a>(&self, _env: rustler::Env<'a>) -> rustler::Term<'a> {
        panic!("ported NIF encoder panic")
    }
}

#[rustler::nif]
fn panic_encode() -> PanicEncode {
    PanicEncode
}

// Both runtimes must turn a body panic into `error:nif_panicked`, rather than
// exposing DREAM's generic BIF panic label.
#[rustler::nif]
fn panic_with_term(_term: rustler::Term<'_>) -> rustler::Term<'_> {
    panic!("ported NIF term panic")
}

// Ordinary container codecs preserve Rustler's source-verified tag and
// precedence rules. In particular, `nil` decodes as `Some(nil)` for
// `Option<Atom>` because Rustler tries T before its absence atom.
#[rustler::nif]
fn option_atom_is_some(value: Option<Atom>) -> bool {
    value.is_some()
}

#[rustler::nif]
fn option_none() -> Option<i64> {
    None
}

#[rustler::nif]
fn tagged_result(value: Result<i64, String>) -> Result<i64, String> {
    value
        .map(|number| number + 1)
        .map_err(|error| format!("seen:{error}"))
}

#[rustler::nif]
fn map_codec(value: HashMap<i64, String>) -> HashMap<i64, String> {
    let mut value = value;
    value.insert(3, "three".to_owned());
    value
}

// Exercise every order-independent map helper. `enif_make_map_from_arrays`
// rejects duplicate exact BEAM keys; the three error probes below pin that
// less-obvious contract separately.
#[rustler::nif]
fn map_helpers<'a>(
    env: rustler::Env<'a>,
    map: rustler::Term<'a>,
) -> rustler::NifResult<rustler::Term<'a>> {
    let empty = rustler::Term::map_new(env);
    let empty_free = rustler::types::map::map_new(env);
    let arrays = rustler::Term::map_from_arrays(env, &["a", "b"], &[1_i64, 2])?;
    let keys = ["a".encode(env), "b".encode(env)];
    let values = [1_i64.encode(env), 2_i64.encode(env)];
    let term_arrays = rustler::Term::map_from_term_arrays(env, &keys, &values)?;
    let pairs = rustler::Term::map_from_pairs(env, &[("a", 1_i64), ("b", 2)])?;

    let got = map.map_get("a")?;
    let size = map.map_size()?;
    let put = map.map_put("c", 3_i64)?;
    let updated = put.map_update("a", 10_i64)?;
    let removed = updated.map_remove("b")?;

    Ok((
        (empty, empty_free, arrays, term_arrays, pairs),
        (got, size, put, updated, removed),
    )
        .encode(env))
}

#[rustler::nif]
fn map_duplicate_arrays(env: rustler::Env<'_>) -> rustler::NifResult<rustler::Term<'_>> {
    rustler::Term::map_from_arrays(env, &[1_i64, 1], &[10_i64, 20])
}

#[rustler::nif]
fn map_duplicate_term_arrays(env: rustler::Env<'_>) -> rustler::NifResult<rustler::Term<'_>> {
    let keys = [1_i64.encode(env), 1_i64.encode(env)];
    let values = [10_i64.encode(env), 20_i64.encode(env)];
    rustler::Term::map_from_term_arrays(env, &keys, &values)
}

#[rustler::nif]
fn map_duplicate_pairs(env: rustler::Env<'_>) -> rustler::NifResult<rustler::Term<'_>> {
    rustler::Term::map_from_pairs(env, &[(1_i64, 10_i64), (1, 20)])
}

#[rustler::nif]
fn range_bounds(value: RangeInclusive<i64>) -> (i64, i64) {
    (*value.start(), *value.end())
}

#[rustler::nif]
fn path_from_iolist(value: &Path) -> PathBuf {
    value.to_owned()
}

#[cfg(unix)]
#[rustler::nif]
fn non_utf8_path() -> PathBuf {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    PathBuf::from(OsString::from_vec(vec![0xff]))
}

#[rustler::nif]
fn truthy(value: rustler::types::truthy::Truthy) -> rustler::types::truthy::Truthy {
    value
}

#[rustler::nif]
fn erl_option_atom_is_some(value: ErlOption<Atom>) -> bool {
    value.is_some()
}

#[rustler::nif]
fn erl_option_none() -> ErlOption<i64> {
    ErlOption::none()
}

#[rustler::nif]
fn list_helpers<'a>(
    env: rustler::Env<'a>,
    list: rustler::Term<'a>,
) -> rustler::NifResult<rustler::Term<'a>> {
    let decoded: rustler::NifResult<Vec<i64>> = list
        .into_list_iterator()?
        .map(|term| term.decode())
        .collect();
    let length = list.list_length()?;
    let (head, tail) = list.list_get_cell()?;
    let reversed = list.list_reverse()?;
    let prepended = list.list_prepend(0_i64);
    let empty = rustler::Term::list_new_empty(env);
    Ok((decoded?, length, head, tail, reversed, prepended, empty).encode(env))
}

#[rustler::nif]
fn list_iterator_sum(list: ListIterator<'_>) -> rustler::NifResult<i64> {
    list.map(|term| term.decode::<i64>()).sum()
}

type MapPair<'a> = (rustler::Term<'a>, rustler::Term<'a>);
type TaggedMapPair<'a> = (bool, rustler::Term<'a>, rustler::Term<'a>);
type MapIteratorPaths<'a> = (
    Vec<MapPair<'a>>,
    Vec<MapPair<'a>>,
    Vec<TaggedMapPair<'a>>,
    bool,
);

#[rustler::nif]
fn map_iterator_decode_count(iterator: MapIterator<'_>) -> usize {
    iterator.count()
}

#[rustler::nif]
fn map_iterator_paths<'a>(map: rustler::Term<'a>) -> rustler::NifResult<MapIteratorPaths<'a>> {
    let forward = MapIterator::new(map)
        .ok_or(rustler::Error::BadArg)?
        .collect();
    let reverse = rustler::types::map::MapIterator::new(map)
        .ok_or(rustler::Error::BadArg)?
        .rev()
        .collect();

    let mut iterator = MapIterator::new(map).ok_or(rustler::Error::BadArg)?;
    let mut mixed = Vec::new();
    loop {
        let Some((key, value)) = iterator.next() else {
            break;
        };
        mixed.push((true, key, value));

        let Some((key, value)) = iterator.next_back() else {
            break;
        };
        mixed.push((false, key, value));
    }
    let exhausted = iterator.next().is_none() && iterator.next_back().is_none();

    Ok((forward, reverse, mixed, exhausted))
}

#[rustler::nif]
fn tuple_helpers<'a>(
    env: rustler::Env<'a>,
    tuple: rustler::Term<'a>,
) -> rustler::NifResult<rustler::Term<'a>> {
    let terms = rustler::types::tuple::get_tuple(tuple)?;
    Ok(rustler::types::tuple::make_tuple(env, &terms))
}

#[rustler::nif]
fn binary_helpers<'a>(
    env: rustler::Env<'a>,
    iolist: rustler::Term<'a>,
    binary: Binary<'a>,
) -> rustler::NifResult<rustler::Term<'a>> {
    let flattened = Binary::from_iolist(iolist)?;
    let decoded = iolist.decode_as_binary()?;
    let from_term = Binary::from_term(binary.to_term(env))?;
    let into_binary = binary.to_term(env).into_binary()?;
    let from_owned = Binary::from_owned(OwnedBinary::from_unowned(&binary).unwrap(), env);
    let released = binary.to_owned().unwrap().release(env);
    let collected: OwnedBinary = [120_u8, 121, 122].into_iter().collect();
    let collected = collected.release(env);
    let from_binary: rustler::Term<'a> = binary.into();
    Ok((
        flattened,
        decoded,
        from_term,
        into_binary,
        from_owned,
        released,
        (collected, from_binary),
    )
        .encode(env))
}

#[rustler::nif]
fn inspect_term(
    term: rustler::Term<'_>,
) -> (
    String,
    String,
    (bool, bool, bool, bool, bool, bool),
    (bool, bool, bool, bool, bool, bool, bool),
) {
    (
        format!("{:?}", term.get_type()),
        format!("{:?}", rustler::dynamic::get_type(term)),
        (
            term.is_atom(),
            term.is_binary(),
            term.is_empty_list(),
            term.is_fun(),
            term.is_list(),
            term.is_map(),
        ),
        (
            term.is_number(),
            term.is_pid(),
            term.is_port(),
            term.is_ref(),
            term.is_tuple(),
            term.is_float(),
            term.is_integer(),
        ),
    )
}

#[rustler::nif]
fn serde_profile_echo(
    rustler::SerdeTerm(profile): rustler::SerdeTerm<SerdeProfile>,
) -> rustler::SerdeTerm<SerdeProfile> {
    rustler::SerdeTerm(profile)
}

#[rustler::nif]
fn serde_mode_echo(
    rustler::SerdeTerm(mode): rustler::SerdeTerm<SerdeMode>,
) -> rustler::SerdeTerm<SerdeMode> {
    rustler::SerdeTerm(mode)
}

#[rustler::nif]
fn serde_direct_probe<'a>(
    env: rustler::Env<'a>,
    text: rustler::Term<'a>,
) -> rustler::NifResult<(rustler::Term<'a>, usize, bool)> {
    let borrowed: &str = rustler::serde::from_term(text)?;
    let encoded = rustler::serde::to_term(env, borrowed.to_uppercase())?;
    let rejected = matches!(
        rustler::serde::to_term(env, f64::NAN),
        Err(rustler::serde::Error::NonFiniteFloat)
    );
    Ok((encoded, borrowed.len(), rejected))
}

#[rustler::nif]
fn serde_nonfinite_f32(which: u8) -> rustler::SerdeTerm<f32> {
    rustler::SerdeTerm(match which {
        0 => f32::NAN,
        1 => f32::INFINITY,
        _ => f32::NEG_INFINITY,
    })
}

#[rustler::nif]
fn serde_nonfinite_f64(which: u8) -> rustler::SerdeTerm<f64> {
    rustler::SerdeTerm(match which {
        0 => f64::NAN,
        1 => f64::INFINITY,
        _ => f64::NEG_INFINITY,
    })
}

#[rustler::nif]
fn serde_badarg_then_raise(env: rustler::Env<'_>) -> rustler::NifResult<()> {
    let _discarded = f32::NAN.encode(env);
    Err(rustler::Error::RaiseAtom("after_nonfinite"))
}

#[rustler::nif]
fn noop() {}

#[rustler::nif]
fn scale(values: Vec<i64>, factor: i64) -> Vec<i64> {
    values
        .into_iter()
        .map(|value| value.saturating_mul(factor))
        .collect()
}

#[rustler::nif]
fn tag(label: String, number: i64) -> (String, i64) {
    let characters = label.chars().count() as i64;
    (format!("{label}:{number}"), characters)
}

// OTP tracer callbacks run without a calling BEAM process. Keep the exact
// authored state and event terms in this callback's environment.
#[nif]
fn enabled(tag: Atom, state: rustler::Term<'_>, _tracee: rustler::Term<'_>) -> Atom {
    let marker: Option<(LocalPid, (Atom, rustler::Term<'_>, rustler::Term<'_>))> =
        state.decode().ok();
    match marker.map(|(_, (mode, _, _))| mode) {
        Some(mode) if tag == tracer_trace_status() && mode == meta_remove() => tracer_remove(),
        Some(mode)
            if (tag == tracer_call() || tag == tracer_exception_from()) && mode == meta_emit() =>
        {
            tracer_trace()
        }
        _ => tracer_discard(),
    }
}

// The send fixture requires these optional callbacks: a generic fallback
// discards the event, so successful delivery proves OTP's family precedence.
#[nif]
fn enabled_send(tag: Atom, _state: rustler::Term<'_>, _tracee: rustler::Term<'_>) -> Atom {
    if tag == tracer_send() {
        tracer_trace()
    } else {
        tracer_discard()
    }
}

#[nif]
fn trace<'a>(
    env: rustler::Env<'a>,
    tag: Atom,
    state: rustler::Term<'a>,
    tracee: rustler::Term<'a>,
    message: rustler::Term<'a>,
    options: rustler::Term<'a>,
) -> rustler::NifResult<Atom> {
    let (observer, _marker): (LocalPid, rustler::Term<'a>) = state.decode()?;
    env.send(
        &observer,
        (custom_meta(), tag, state, tracee, message, options),
    )
    .map_err(|_| rustler::Error::BadArg)?;
    Ok(tracer_ok())
}

#[nif]
fn trace_send<'a>(
    env: rustler::Env<'a>,
    tag: Atom,
    state: rustler::Term<'a>,
    tracee: rustler::Term<'a>,
    message: rustler::Term<'a>,
    options: rustler::Term<'a>,
) -> rustler::NifResult<Atom> {
    let (observer, _marker): (LocalPid, rustler::Term<'a>) = state.decode()?;
    env.send(
        &observer,
        (custom_trace(), tag, state, tracee, message, options),
    )
    .map_err(|_| rustler::Error::BadArg)?;
    Ok(tracer_ok())
}

rustler::init!("Elixir.PortedNif.Native", load = load);
