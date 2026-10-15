//! Smoke test: the shim's `#[nif]` lowers to a `#[bif]` and `init!` binds the
//! module, using a Rustler-shaped source at this test crate's root.
//!
//! This exercises the macro lowering and the derived BIF metadata. The facade
//! path rewrite (`::rustler::__private::*`) is only taken when an *external*
//! crate depends on `rustler`; this crate's own test resolves `rustler` as
//! itself, so `#[bif]` emits absolute `::dreamvm_*` paths (hence the
//! dev-dependencies). The full external-crate path is proven end-to-end by the
//! ported-nif differential.

// A Rustler crate binds its BEAM module once at the crate root.
rustler::init!("dreamvm_rustler_timeslice_test", load = runtime_proof::load);

mod query_atoms {
    rustler::atoms! {
        rustler_dirty_cross_home,
    }
}

// A borrowed binary argument (Rustler's `Binary<'a>`) with an unmodified body.
#[rustler::nif]
fn checksum(binary: rustler::Binary<'_>) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}

// A `name` override and std passthrough argument/return types.
#[rustler::nif(name = "scale_up")]
fn scale(values: Vec<i64>, factor: i64) -> Vec<i64> {
    values
        .into_iter()
        .map(|v| v.saturating_mul(factor))
        .collect()
}

// A fallible NIF: `Ok` returns the value, `Err(Error::Atom(_))` returns the
// bare atom (Rustler's return semantics), other `Error` variants raise. The
// normal semantic layer handles the `NifResult` before `#[bif]` sees it. This case
// only has to *compile* here (no VM); the runtime bytes are proven by the
// ported-nif differential.
#[rustler::nif]
fn classify(n: i64) -> rustler::NifResult<i64> {
    if n < 0 {
        Err(rustler::Error::Atom("negative"))
    } else {
        Ok(n * 2)
    }
}

// A dirty NIF keeps its source signature. The selected runtime owns worker
// admission and cancellation; neither becomes a BEAM argument.
#[rustler::nif(schedule = "DirtyCpu")]
fn heavy_sum(values: Vec<i64>) -> i64 {
    values.iter().sum()
}

static DIRTY_RESOURCE_IDENTITY_DROPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static DIRTY_RESOURCE_COMPLETION_DROPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static DIRTY_RESOURCE_BODY_STARTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static DIRTY_RESOURCE_BODY_RELEASE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static DIRTY_RESOURCE_BODY_FINISHED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

struct DirtyResource {
    value: std::sync::atomic::AtomicI64,
    bytes: Vec<u8>,
}

#[rustler::resource_impl(name = "shim-smoke-dirty-resource")]
impl rustler::Resource for DirtyResource {}

impl Drop for DirtyResource {
    fn drop(&mut self) {
        match self.value.load(std::sync::atomic::Ordering::SeqCst) {
            41 => {
                DIRTY_RESOURCE_IDENTITY_DROPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            99 => {
                DIRTY_RESOURCE_COMPLETION_DROPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            _ => {}
        }
    }
}

struct OtherDirtyResource;

#[rustler::resource_impl(name = "shim-smoke-other-dirty-resource")]
impl rustler::Resource for OtherDirtyResource {}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_resource_new(value: i64) -> rustler::ResourceArc<DirtyResource> {
    rustler::ResourceArc::new(DirtyResource {
        value: std::sync::atomic::AtomicI64::new(value),
        bytes: vec![value as u8; 128],
    })
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_resource_read_owned(resource: rustler::ResourceArc<DirtyResource>) -> i64 {
    resource.value.load(std::sync::atomic::Ordering::SeqCst)
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_resource_read_borrowed(resource: &DirtyResource) -> i64 {
    resource.value.load(std::sync::atomic::Ordering::SeqCst)
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_resource_echo(
    resource: rustler::ResourceArc<DirtyResource>,
) -> rustler::ResourceArc<DirtyResource> {
    resource
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_resource_make_binary<'a>(
    env: rustler::Env<'a>,
    resource: rustler::ResourceArc<DirtyResource>,
) -> rustler::Binary<'a> {
    resource.make_binary(env, |resource| resource.bytes.as_slice())
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_resource_read_binary(resource: rustler::ResourceArc<DirtyResource>) -> i64 {
    resource.value.load(std::sync::atomic::Ordering::SeqCst)
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_resource_wrong_type(_resource: rustler::ResourceArc<OtherDirtyResource>) -> bool {
    true
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_resource_hold(
    resource: rustler::ResourceArc<DirtyResource>,
) -> rustler::ResourceArc<DirtyResource> {
    DIRTY_RESOURCE_BODY_STARTED.store(true, std::sync::atomic::Ordering::Release);
    while !DIRTY_RESOURCE_BODY_RELEASE.load(std::sync::atomic::Ordering::Acquire) {
        std::thread::yield_now();
    }
    DIRTY_RESOURCE_BODY_FINISHED.store(true, std::sync::atomic::Ordering::Release);
    resource
}

struct DirtyBorrowed<'a>(&'a [u8]);

impl<'a> rustler::Decoder<'a> for DirtyBorrowed<'a> {
    fn decode(term: rustler::Term<'a>) -> rustler::NifResult<Self> {
        let binary: rustler::Binary<'a> = term.decode()?;
        Ok(Self(binary.as_slice()))
    }
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_semantic_roundtrip<'a>(
    env: rustler::Env<'a>,
    term: rustler::Term<'a>,
    binary: rustler::Binary<'a>,
    borrowed: DirtyBorrowed<'a>,
    reference: rustler::Reference<'a>,
) -> rustler::NifResult<rustler::Term<'a>> {
    if binary.as_slice() != borrowed.0 {
        return Err(rustler::Error::BadArg);
    }
    Ok(rustler::Encoder::encode(&(term, binary, reference), env))
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_semantic_raise(value: i64) -> rustler::NifResult<i64> {
    Err(rustler::Error::RaiseTerm(Box::new(value)))
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_semantic_panic(_value: i64) -> i64 {
    panic!("dirty Rustler body panic")
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_semantic_atom_error() -> rustler::NifResult<i64> {
    Err(rustler::Error::Atom("dirty_atom_needs_d2"))
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_semantic_term_error() -> rustler::NifResult<i64> {
    // Even an integer payload needs Rustler's fixed `error` tuple tag. That
    // tag must be admitted by the selected VM on the scheduler; a canonical
    // process-global identity is not a substitute for per-VM admission.
    Err(rustler::Error::Term(Box::new(23_i64)))
}

#[allow(unsafe_code)]
#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_vm_ops<'a>(
    env: rustler::Env<'a>,
    existing: rustler::Atom,
) -> rustler::NifResult<rustler::Term<'a>> {
    let admitted = rustler::Atom::from_str(env, "d2_worker_atom")?;
    let reference = env.make_ref();
    let (safe, safe_used) = env
        .binary_to_term(&[131, 97, 42, 0])
        .ok_or(rustler::Error::BadArg)?;
    let mut trusted_bytes = vec![131, 119, 15];
    trusted_bytes.extend_from_slice(b"d2_trusted_atom");
    #[allow(unsafe_code)]
    let (trusted, trusted_used) = unsafe {
        env.binary_to_term_trusted(&trusted_bytes)
            .ok_or(rustler::Error::BadArg)?
    };
    Ok(rustler::Encoder::encode(
        &(
            existing,
            admitted,
            reference,
            safe,
            safe_used as u64,
            trusted,
            trusted_used as u64,
        ),
        env,
    ))
}

static DIRTY_SEND_ENCODER_RAN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static DIRTY_EXITING_SEND_STARTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static DIRTY_EXITING_SEND_RELEASE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

struct DirtySendObservedEncoder;

impl rustler::Encoder for DirtySendObservedEncoder {
    fn encode<'a>(&self, env: rustler::Env<'a>) -> rustler::Term<'a> {
        DIRTY_SEND_ENCODER_RAN.store(true, std::sync::atomic::Ordering::SeqCst);
        rustler::Encoder::encode(&1_i64, env)
    }
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_send_rejected(env: rustler::Env<'_>, pid: rustler::LocalPid) -> bool {
    env.send(&pid, DirtySendObservedEncoder).is_ok()
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_cross_home_queries(
    env: rustler::Env<'_>,
    target: rustler::LocalPid,
) -> (rustler::LocalPid, bool, Option<rustler::LocalPid>) {
    let registered = query_atoms::rustler_dirty_cross_home();
    (
        env.pid(),
        target.clone().is_alive(env),
        env.whereis_pid(registered),
    )
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_cross_home_send(env: rustler::Env<'_>, target: rustler::LocalPid, message: i64) -> bool {
    env.send(&target, message).is_ok()
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_send_after_release(env: rustler::Env<'_>, target: rustler::LocalPid) -> bool {
    DIRTY_EXITING_SEND_STARTED.store(true, std::sync::atomic::Ordering::Release);
    while !DIRTY_EXITING_SEND_RELEASE.load(std::sync::atomic::Ordering::Acquire) {
        std::thread::yield_now();
    }
    env.send(&target, 99_i64).is_ok()
}

static DIRTY_RUN_TO_COMPLETION_RAN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static DIRTY_SATURATION_RAN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static DIRTY_ADMISSION_STARTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static DIRTY_ADMISSION_RELEASE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static DIRTY_ADMISSION_FINISHED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_run_to_completion() {
    DIRTY_RUN_TO_COMPLETION_RAN.store(true, std::sync::atomic::Ordering::Release);
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_saturation_probe() {
    DIRTY_SATURATION_RAN.store(true, std::sync::atomic::Ordering::Release);
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_hold_admission() {
    DIRTY_ADMISSION_STARTED.store(true, std::sync::atomic::Ordering::Release);
    while !DIRTY_ADMISSION_RELEASE.load(std::sync::atomic::Ordering::Acquire) {
        std::thread::yield_now();
    }
    DIRTY_ADMISSION_FINISHED.store(true, std::sync::atomic::Ordering::Release);
}

// Rustler stores one final value for each repeated option. A final `Normal`
// must remove the earlier dirty class (and therefore must not synthesize a
// token), while semantic return conversion still applies.
#[rustler::nif(
    name = "discarded_normal_name",
    schedule = "DirtyCpu",
    name = "normal_final",
    schedule = "Normal"
)]
fn fallible_normal_last(n: i64) -> rustler::NifResult<i64> {
    if n < 0 {
        Err(rustler::Error::Atom("negative"))
    } else {
        Ok(n)
    }
}

// Conversely, the final `DirtyIo` wins and composes the return fold with the
// ignored trailing token. The final name wins independently of schedule.
#[rustler::nif(
    schedule = "Normal",
    name = "discarded_dirty_name",
    schedule = "DirtyCpu",
    name = "dirty_io_final",
    schedule = "DirtyIo"
)]
fn dirty_io_last(n: i64) -> i64 {
    n
}

// Rustler's Env is execution context, not a BEAM argument. The shim exposes
// only the first real call-scoped verb for now: consume_timeslice.
#[rustler::nif]
fn consume_once(env: rustler::Env<'_>, percent: i32) -> bool {
    rustler::schedule::consume_timeslice(env, percent)
}

// The first public arena consumer: the raw argument is rooted under one
// invariant call lifetime, and the selected root is moved back out after the
// body returns. `get_env` and same-call `in_env` use that same arena identity.
#[rustler::nif]
fn echo_term(env: rustler::Env<'_>, term: rustler::Term<'_>) -> rustler::Term<'_> {
    assert!(term.get_env() == env);
    term.in_env(env)
}

#[rustler::nif]
fn panic_with_term(_term: rustler::Term<'_>) -> rustler::Term<'_> {
    panic!("term body panic")
}

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_consume_once(env: rustler::Env<'_>, percent: i32) -> bool {
    rustler::schedule::consume_timeslice(env, percent)
}

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_consume_again(env: rustler::Env<'_>, percent: i32) -> bool {
    rustler::schedule::consume_timeslice(env, percent)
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

#[test]
fn init_binds_the_module_at_crate_root() {
    assert_eq!(__DREAM_RUSTLER_MODULE, "dreamvm_rustler_timeslice_test");
}

#[test]
fn dirty_nif_lowers_with_derived_metadata() {
    assert_eq!(HEAVY_SUM_MODULE, "dreamvm_rustler_timeslice_test");
    assert_eq!(HEAVY_SUM_NAME, "heavy_sum");
    // The synthesized token is NOT counted in the BEAM arity.
    assert_eq!(HEAVY_SUM_ARITY, 1);
}

#[test]
fn nif_lowers_to_bif_with_derived_metadata() {
    assert_eq!(CHECKSUM_MODULE, "dreamvm_rustler_timeslice_test");
    assert_eq!(CHECKSUM_NAME, "checksum");
    assert_eq!(CHECKSUM_ARITY, 1);
    assert_eq!(SCALE_NAME, "scale_up");
    assert_eq!(SCALE_ARITY, 2);
    assert_eq!(CLASSIFY_ARITY, 1);
}

#[test]
fn every_rustler_registration_is_explicit_and_body_owned() {
    use dreamvm_bif_traits::{
        DeclaredBifCostProvenance, NativeAuthoringSurface, ReductionChargeOwner,
    };
    let entries: Vec<_> =
        inventory::iter::<dreamvm_process::process_bif::SelectedProcessBifRegistration>
            .into_iter()
            .filter(|entry| entry.module == "dreamvm_rustler_timeslice_test")
            .collect();
    assert!(!entries.is_empty());
    for entry in entries {
        assert_eq!(entry.cost_model.constant(), Some(1));
        assert_eq!(
            entry.cost_metadata.declared_provenance,
            DeclaredBifCostProvenance::Explicit
        );
        assert_eq!(
            entry.cost_metadata.authoring_surface,
            NativeAuthoringSurface::Rustler
        );
        assert_eq!(
            entry.cost_metadata.charge_owner,
            ReductionChargeOwner::DispatchDescriptorAndBody
        );
    }
}

// These callbacks run through the existing real NIF-stub fixture and the
// scheduler's canonical module-load transaction, never a direct shim adapter.
mod runtime_proof {
    use super::*;
    use rustler::Encoder;

    rustler::atoms! { kept, raised, new, read, echo, binary, hold, codec, subbinary, resource_roundtrip }

    pub(super) fn load(env: rustler::Env<'_>, _info: rustler::Term<'_>) -> bool {
        env.register::<DirtyResource>().is_ok()
    }

    fn body<'a>(
        env: rustler::Env<'a>,
        input: rustler::Term<'a>,
    ) -> rustler::NifResult<rustler::Term<'a>> {
        CALLBACKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Ok((action, value)) = input.decode::<(rustler::Atom, rustler::Term<'_>)>()
            && action == codec()
        {
            return Ok((value.to_binary().release(env), value.hash_phash2()).encode(env));
        }
        if let Ok((action, source, offset, length)) =
            input.decode::<(rustler::Atom, rustler::Binary<'_>, usize, usize)>()
            && action == subbinary()
        {
            return Ok(source.make_subbinary(offset, length)?.encode(env));
        }
        if let Ok((action, value)) = input.decode::<(rustler::Atom, i64)>()
            && action == resource_roundtrip()
        {
            let original = rustler::ResourceArc::new(DirtyResource {
                value: std::sync::atomic::AtomicI64::new(value),
                bytes: vec![value as u8; 128],
            })
            .encode(env);
            let bytes = original.to_binary();
            let (decoded, used) = env
                .binary_to_term(bytes.as_slice())
                .ok_or(rustler::Error::BadArg)?;
            let resource = decoded.decode::<rustler::ResourceArc<DirtyResource>>()?;
            return Ok((
                original == decoded,
                used == bytes.as_slice().len(),
                resource.value.load(std::sync::atomic::Ordering::SeqCst),
            )
                .encode(env));
        }
        if let Ok(mode) = input.decode::<i64>() {
            return match mode {
                0 => Ok((kept(), vec![1_i64, 2], 41_i64).encode(env)),
                1 => Err(rustler::Error::RaiseTerm(Box::new((raised(), 77_i64)))),
                2 => Err(rustler::Error::BadArg),
                3 => panic!("native callback panic"),
                4 => Ok(rustler::schedule::consume_timeslice(env, 100).encode(env)),
                5 => Ok(env.send(&env.pid(), 73_i64).is_ok().encode(env)),
                _ => Err(rustler::Error::BadArg),
            };
        }
        if let Ok((action, value)) = input.decode::<(rustler::Atom, i64)>()
            && action == new()
        {
            return Ok(rustler::ResourceArc::new(DirtyResource {
                value: std::sync::atomic::AtomicI64::new(value),
                bytes: vec![value as u8; 128],
            })
            .encode(env));
        }
        if let Ok((action, resource)) =
            input.decode::<(rustler::Atom, rustler::ResourceArc<DirtyResource>)>()
        {
            if action == read() {
                return Ok(resource
                    .value
                    .load(std::sync::atomic::Ordering::SeqCst)
                    .encode(env));
            }
            if action == echo() {
                return Ok(resource.encode(env));
            }
            if action == binary() {
                return Ok(resource
                    .make_binary(env, |resource| resource.bytes.as_slice())
                    .encode(env));
            }
            if action == hold() {
                DIRTY_RESOURCE_BODY_STARTED.store(true, std::sync::atomic::Ordering::Release);
                while !DIRTY_RESOURCE_BODY_RELEASE.load(std::sync::atomic::Ordering::Acquire) {
                    std::thread::yield_now();
                }
                let result = resource.encode(env);
                DIRTY_RESOURCE_BODY_FINISHED.store(true, std::sync::atomic::Ordering::Release);
                return Ok(result);
            }
        }
        if let Ok((target, value)) = input.decode::<(rustler::LocalPid, i64)>() {
            let caller_live = env.is_process_alive(env.pid());
            let target_live = env.is_process_alive(target.clone());
            let registered =
                env.whereis_pid(query_atoms::rustler_dirty_cross_home()) == Some(target.clone());
            let sent = env.send(&target, value).is_ok();
            DIRTY_RESOURCE_BODY_STARTED.store(true, std::sync::atomic::Ordering::Release);
            while !DIRTY_RESOURCE_BODY_RELEASE.load(std::sync::atomic::Ordering::Acquire) {
                std::thread::yield_now();
            }
            DIRTY_RESOURCE_BODY_FINISHED.store(true, std::sync::atomic::Ordering::Release);
            return Ok((caller_live, target_live, registered, sent).encode(env));
        }
        Err(rustler::Error::BadArg)
    }

    #[rustler::nif]
    fn rustler_consume_timeslice<'a>(
        env: rustler::Env<'a>,
        input: rustler::Term<'a>,
    ) -> rustler::NifResult<rustler::Term<'a>> {
        body(env, input)
    }
    #[rustler::nif(schedule = "DirtyCpu")]
    fn rustler_fallible_consume_timeslice<'a>(
        env: rustler::Env<'a>,
        input: rustler::Term<'a>,
    ) -> rustler::NifResult<rustler::Term<'a>> {
        body(env, input)
    }
}

static CALLBACKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PROOF_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct ReleaseBody;
impl Drop for ReleaseBody {
    fn drop(&mut self) {
        DIRTY_RESOURCE_BODY_RELEASE.store(true, std::sync::atomic::Ordering::Release);
    }
}

fn reset_body() {
    DIRTY_RESOURCE_BODY_STARTED.store(false, std::sync::atomic::Ordering::Release);
    DIRTY_RESOURCE_BODY_RELEASE.store(false, std::sync::atomic::Ordering::Release);
    DIRTY_RESOURCE_BODY_FINISHED.store(false, std::sync::atomic::Ordering::Release);
}

fn fixture() -> (
    dreamvm_sched::Scheduler,
    std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let repr = dreamvm_loader::parse_beam(include_bytes!(
        "../../dreamvm-interp/tests/fixtures/dreamvm_rustler_timeslice_test.beam"
    ))
    .expect("parse committed Rustler NIF-stub fixture");
    let module = dreamvm_ir::lower(&repr, &bifs).expect("lower real Rustler NIF-stub fixture");
    let erlang = dreamvm_loader::parse_beam(include_bytes!(
        "../../dreamvm-test-fixtures/fixtures/otp/erlang.beam"
    ))
    .expect("parse committed OTP erlang dependency");
    let erlang = dreamvm_ir::lower(&erlang, &bifs).expect("lower committed OTP erlang dependency");
    let mut scheduler =
        dreamvm_sched::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs)
            .expect("qualified test VM clock");
    scheduler
        .activate_portable_module(std::sync::Arc::new(erlang))
        .expect("activate committed OTP erlang dependency");
    let owner = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact fixture generation");
    (scheduler, owner)
}

fn spawn(
    scheduler: &mut dreamvm_sched::Scheduler,
    owner: &std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
) -> dreamvm_term::Pid {
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("admit fixture function");
    scheduler.spawn_activated_module(
        owner.clone(),
        dreamvm_sched::EntryPoint {
            function,
            args: Vec::new(),
        },
        dreamvm_process::SpawnOpts::default(),
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Atom(String),
    Small(i64),
    Tuple(usize),
    Cons,
    Nil,
    End,
}
#[derive(Default)]
struct Tokens(Vec<Token>);
impl dreamvm_term::OwnedTermVisitor for Tokens {
    type Error = ();
    fn visit(&mut self, event: dreamvm_term::OwnedTermVisitEvent) -> Result<(), ()> {
        self.0.push(match event {
            dreamvm_term::OwnedTermVisitEvent::Atom(atom) => Token::Atom(atom.as_str().to_owned()),
            dreamvm_term::OwnedTermVisitEvent::Small(value) => Token::Small(value),
            dreamvm_term::OwnedTermVisitEvent::BeginTuple { arity } => Token::Tuple(arity),
            dreamvm_term::OwnedTermVisitEvent::BeginCons => Token::Cons,
            dreamvm_term::OwnedTermVisitEvent::Nil => Token::Nil,
            dreamvm_term::OwnedTermVisitEvent::End => Token::End,
            _ => return Err(()),
        });
        Ok(())
    }
}
fn tokens(value: dreamvm_term::OwnedTerm) -> Vec<Token> {
    let mut visitor = Tokens::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("fixture result uses scalar tuple roles"));
    visitor.0
}

fn exception_observation(error: dreamvm_interp::InterpError) -> String {
    let dreamvm_interp::InterpError::OwnedUncaughtException(error) = error else {
        return format!("{error:?}");
    };
    struct Observation(Vec<String>);
    impl dreamvm_term::OwnedTermVisitor for Observation {
        type Error = ();
        fn visit(&mut self, event: dreamvm_term::OwnedTermVisitEvent) -> Result<(), ()> {
            use dreamvm_term::OwnedTermVisitEvent as Event;
            self.0.push(match event {
                Event::Atom(atom) => atom.as_str().to_owned(),
                Event::Small(value) => value.to_string(),
                Event::BeginTuple { arity } => format!("tuple({arity})"),
                Event::BeginCons => "cons".into(),
                Event::Nil => "nil".into(),
                Event::End => "end".into(),
                Event::BeginMap { pair_count } => format!("map({pair_count})"),
                Event::Binary { bytes, tail_bits } => format!("binary({bytes:?}, {tail_bits})"),
                Event::Float(value) => format!("float({value})"),
                Event::BigInt { sign, limbs } => format!("bigint({sign:?}, {limbs:?})"),
                Event::Reference(value) => format!("ref({value:?})"),
                Event::Pid(value) => format!("pid({value:?})"),
                Event::Port(value) => format!("port({value:?})"),
                Event::BeginFun(header) => format!(
                    "fun({}:{}/{})",
                    header.module.as_str(),
                    header.function.as_str(),
                    header.arity
                ),
                Event::BeginNativeRecord(_) => "record".into(),
            });
            Ok(())
        }
    }
    fn observe(value: dreamvm_term::OwnedTerm) -> Vec<String> {
        let mut visitor = Observation(Vec::new());
        value
            .visit_consuming(&mut visitor)
            .unwrap_or_else(|_| panic!("cannot observe detached exception roles"));
        visitor.0
    }
    let (class, flags, reason, stack) = error.into_parts();
    format!(
        "class={class:?} flags={flags:?} reason={:?} stack={:?}",
        observe(reason),
        observe(stack)
    )
}

async fn run(scheduler: &mut dreamvm_sched::Scheduler, pid: &dreamvm_term::Pid) -> Vec<Token> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match scheduler.run_one() {
            dreamvm_sched::RunResult::Exited(
                done,
                dreamvm_sched::SchedulerExitReason::Normal,
                value,
            ) if done == *pid => return tokens(value),
            dreamvm_sched::RunResult::Exited(done, reason, _) if done == *pid => {
                panic!("native fixture exits abnormally: {reason:?}")
            }
            dreamvm_sched::RunResult::Exception(done, reason) if done == *pid => panic!(
                "native fixture exception: {}",
                exception_observation(reason)
            ),
            _ => {}
        }
        assert!(
            std::time::Instant::now() < deadline,
            "native fixture did not finish"
        );
        tokio::task::yield_now().await;
    }
}
async fn initialized() -> (
    dreamvm_sched::Scheduler,
    std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let (mut scheduler, owner) = fixture();
    let load = spawn(&mut scheduler, &owner, "runtime_load");
    assert_eq!(
        run(&mut scheduler, &load).await,
        vec![Token::Atom("ok".into())]
    );
    (scheduler, owner)
}

// Real BEAM wrapper drivers use the scheduler runtime's canonical stack.
fn on_scheduler_stack(body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .name("rustler-smoke-scheduler".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(body)
        .expect("start production-stack fixture")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

#[test]
fn dirty_semantic_codec_arena_rehydrates_borrowed_and_term_values_off_slot() {
    on_scheduler_stack(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .enable_all()
            .build()
            .expect("create smoke runtime");
        runtime.block_on(async {
            let _serial = PROOF_LOCK.lock().await;
            CALLBACKS.store(0, std::sync::atomic::Ordering::SeqCst);
            let (mut scheduler, owner) = initialized().await;
            let pid = spawn(&mut scheduler, &owner, "runtime_outcomes");
            assert_eq!(
                run(&mut scheduler, &pid).await,
                vec![Token::Atom("ok".into())]
            );
            assert_eq!(
                CALLBACKS.load(std::sync::atomic::Ordering::SeqCst),
                10,
                "each callback body runs once despite staged preparation"
            );
            let pid = spawn(&mut scheduler, &owner, "runtime_sends");
            assert_eq!(
                run(&mut scheduler, &pid).await,
                vec![Token::Atom("ok".into())]
            );
        });
    });
}

#[test]
fn selected_rustler_wire_hash_and_subbinary_match_live_beam_contracts() {
    on_scheduler_stack(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .enable_all()
            .build()
            .expect("create smoke runtime");
        runtime.block_on(async {
            let _serial = PROOF_LOCK.lock().await;
            let (mut scheduler, owner) = initialized().await;
            CALLBACKS.store(0, std::sync::atomic::Ordering::SeqCst);
            let pid = spawn(&mut scheduler, &owner, "runtime_codec");
            assert_eq!(
                run(&mut scheduler, &pid).await,
                vec![Token::Atom("ok".into())]
            );
            assert_eq!(
                CALLBACKS.load(std::sync::atomic::Ordering::SeqCst),
                40,
                "each normal and dirty callback runs once across codec preparation"
            );
        });
    });
}

#[test]
fn admitted_dirty_resources_preserve_codecs_identity_and_final_drop() {
    on_scheduler_stack(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .enable_all()
            .build()
            .expect("create smoke runtime");
        runtime.block_on(async {
            let _serial = PROOF_LOCK.lock().await;
            DIRTY_RESOURCE_IDENTITY_DROPS.store(0, std::sync::atomic::Ordering::SeqCst);
            let (mut scheduler, owner) = initialized().await;
            let pid = spawn(&mut scheduler, &owner, "runtime_resource");
            assert_eq!(
                run(&mut scheduler, &pid).await,
                vec![
                    Token::Tuple(4),
                    Token::Small(41),
                    Token::Small(41),
                    Token::Atom("true".into()),
                    Token::Small(128),
                    Token::End
                ]
            );
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while DIRTY_RESOURCE_IDENTITY_DROPS.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                let _ = scheduler.run_one();
                assert!(
                    std::time::Instant::now() < deadline,
                    "last native resource owner did not retire"
                );
                tokio::task::yield_now().await;
            }
            assert_eq!(
                DIRTY_RESOURCE_IDENTITY_DROPS.load(std::sync::atomic::Ordering::SeqCst),
                1
            );
        });
    });
}

#[test]
fn admitted_dirty_send_routes_by_caller_home_and_delivers_to_sibling() {
    on_scheduler_stack(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .enable_all()
            .build()
            .expect("create smoke runtime");
        runtime.block_on(async {
            let _serial = PROOF_LOCK.lock().await;
            reset_body();
            let _release = ReleaseBody;
            let (primary, owner) = initialized().await;
            let mut schedulers = dreamvm_sched::SchedulerSet::build(primary, 2).into_schedulers();
            // The primary keeps its already claimed thread. The sibling has not run
            // yet, so its dedicated thread claims that home's existing resident owner.
            let mut sibling = schedulers.pop().expect("the set has its sibling home");
            let mut primary = schedulers.pop().expect("the set has its primary home");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let sibling_stop = std::sync::Arc::clone(&stop);
            let (events, observed) = std::sync::mpsc::channel::<Result<Vec<Token>, String>>();
            let (receiver_ready, receiver_pid) = std::sync::mpsc::sync_channel(1);
            let sibling_owner = owner.clone();
            let driver = std::thread::Builder::new()
                .name("rustler-smoke-sibling".into())
                .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("create sibling scheduler runtime");
                    runtime.block_on(async move {
                        let receiver =
                            spawn(&mut sibling, &sibling_owner, "runtime_cross_home_receiver");
                        receiver_ready
                            .send(receiver)
                            .expect("primary awaits the actual sibling receiver");
                        while !sibling_stop.load(std::sync::atomic::Ordering::Acquire) {
                            let result = sibling.run_one();
                            match result {
                                dreamvm_sched::RunResult::Exited(
                                    _,
                                    dreamvm_sched::SchedulerExitReason::Normal,
                                    value,
                                ) => {
                                    let _ = events.send(Ok(tokens(value)));
                                }
                                dreamvm_sched::RunResult::Exited(_, reason, _) => {
                                    let _ = events.send(Err(format!(
                                        "sibling fixture exits abnormally: {reason:?}"
                                    )));
                                    return;
                                }
                                dreamvm_sched::RunResult::Exception(_, error) => {
                                    let _ = events.send(Err(exception_observation(error)));
                                    return;
                                }
                                _ => {}
                            }
                            if std::time::Instant::now() >= deadline {
                                let _ = events.send(Err(
                                    "sibling scheduler exceeded its proof deadline".into(),
                                ));
                                return;
                            }
                            tokio::task::yield_now().await;
                        }
                    });
                })
                .expect("start production-stack sibling");
            struct StopSibling {
                stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
                driver: Option<std::thread::JoinHandle<()>>,
            }
            impl Drop for StopSibling {
                fn drop(&mut self) {
                    self.stop.store(true, std::sync::atomic::Ordering::Release);
                    DIRTY_RESOURCE_BODY_RELEASE.store(true, std::sync::atomic::Ordering::Release);
                    if let Some(driver) = self.driver.take() {
                        driver
                            .join()
                            .expect("sibling scheduler driver must not panic");
                    }
                }
            }
            let _sibling = StopSibling {
                stop,
                driver: Some(driver),
            };
            let receiver = receiver_pid
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("sibling admits its receiver before caller entry");
            let function = primary
                .atom_table()
                .intern("runtime_cross_home")
                .expect("admit fixture function");
            let entry = primary
                .prepare_selected_direct_entry(function, &[erly_etf::Term::Pid(receiver.to_erly())])
                .expect("retain exact same-VM sibling PID through canonical entry import");
            let caller =
                primary.spawn_activated_module(owner, entry, dreamvm_process::SpawnOpts::default());
            let mut sibling_received = false;
            loop {
                for event in observed.try_iter() {
                    assert_eq!(
                        event.unwrap_or_else(|error| panic!("sibling native fixture: {error}")),
                        vec![Token::Atom("ok".into())]
                    );
                    assert!(
                        !DIRTY_RESOURCE_BODY_FINISHED.load(std::sync::atomic::Ordering::Acquire)
                    );
                    sibling_received = true;
                    DIRTY_RESOURCE_BODY_RELEASE.store(true, std::sync::atomic::Ordering::Release);
                }
                let result = primary.run_one();
                match result {
                    dreamvm_sched::RunResult::Exited(
                        pid,
                        dreamvm_sched::SchedulerExitReason::Normal,
                        value,
                    ) if pid == caller => {
                        assert!(
                            sibling_received,
                            "send must publish before dirty callback returns"
                        );
                        assert_eq!(
                            tokens(value),
                            vec![
                                Token::Tuple(4),
                                Token::Atom("true".into()),
                                Token::Atom("true".into()),
                                Token::Atom("true".into()),
                                Token::Atom("true".into()),
                                Token::End
                            ]
                        );
                        return;
                    }
                    dreamvm_sched::RunResult::Exited(_, reason, _) => {
                        panic!("cross-home caller exits abnormally: {reason:?}")
                    }
                    dreamvm_sched::RunResult::Exception(_, error) => panic!(
                        "cross-home native fixture raised: {}",
                        exception_observation(error)
                    ),
                    _ => {}
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "cross-home native send did not complete"
                );
                tokio::task::yield_now().await;
            }
        });
    });
}

#[test]
fn public_vm_stop_does_not_join_or_retire_an_admitted_dirty_body() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    on_scheduler_stack(|| {
        let host = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        host.block_on(async {
            let _serial = PROOF_LOCK.lock().await;
            reset_body();
            let _release = ReleaseBody;
            DIRTY_RESOURCE_COMPLETION_DROPS.store(0, Ordering::SeqCst);
            let vm = dreamvm_host_runtime::Vm::start_blocking(
                dreamvm_host_runtime::VmConfig::new()
                    .runtime_bundle(dirty_stop_bundle())
                    .shutdown_timeout(Duration::from_millis(100)),
            )
            .unwrap();
            let loaded: erly_symbols::Atom = vm
                .node()
                .eval(
                    "dreamvm_rustler_timeslice_test",
                    "runtime_load",
                    &[] as &[i64],
                    Duration::from_secs(2),
                )
                .await
                .unwrap();
            assert_eq!(loaded.as_str(), "ok");
            let node = vm.node().clone();
            let caller = tokio::spawn(async move {
                node.eval::<i64, i64>(
                    "dreamvm_rustler_timeslice_test",
                    "runtime_cancel",
                    &[],
                    Duration::from_secs(5),
                )
                .await
            });
            tokio::time::timeout(Duration::from_secs(2), async {
                while !DIRTY_RESOURCE_BODY_STARTED.load(Ordering::Acquire) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the real dirty callback must enter before VM stop");
            assert!(!DIRTY_RESOURCE_BODY_FINISHED.load(Ordering::Acquire));
            assert_eq!(DIRTY_RESOURCE_COMPLETION_DROPS.load(Ordering::SeqCst), 0);

            let outcome = tokio::time::timeout(Duration::from_secs(2), vm.stop())
                .await
                .expect("public stop must not join the held dirty worker")
                .unwrap();
            assert!(matches!(
                outcome,
                dreamvm_host_runtime::ShutdownOutcome::Drained
                    | dreamvm_host_runtime::ShutdownOutcome::TimedOut
            ));
            assert!(
                caller.await.unwrap().is_err(),
                "shutdown cannot deliver the held callback's result"
            );
            assert!(!DIRTY_RESOURCE_BODY_FINISHED.load(Ordering::Acquire));
            assert_eq!(DIRTY_RESOURCE_COMPLETION_DROPS.load(Ordering::SeqCst), 0);

            // The admitted arena retains its registered resource and loaded
            // callback capability after the public VM has released its services.
            DIRTY_RESOURCE_BODY_RELEASE.store(true, Ordering::Release);
            tokio::time::timeout(Duration::from_secs(2), async {
                while !DIRTY_RESOURCE_BODY_FINISHED.load(Ordering::Acquire)
                    || DIRTY_RESOURCE_COMPLETION_DROPS.load(Ordering::SeqCst) == 0
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the abandoned dirty completion must retire its last resource");
            assert_eq!(DIRTY_RESOURCE_COMPLETION_DROPS.load(Ordering::SeqCst), 1);
        });
    });
}

fn dirty_stop_bundle() -> dreamvm_host_runtime::RuntimeBundle {
    use dreamvm_code_server::{APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER};
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Write};

    let app = b"{application, dirty_stop_probe, [{vsn, \"1.0.0\"}, {modules, [dreamvm_rustler_timeslice_test, erlang]}]}.";
    let files: [(&str, &[u8]); 3] = [
        ("ebin/dirty_stop_probe.app", app),
        (
            "ebin/dreamvm_rustler_timeslice_test.beam",
            include_bytes!(
                "../../dreamvm-interp/tests/fixtures/dreamvm_rustler_timeslice_test.beam"
            ),
        ),
        (
            "ebin/erlang.beam",
            include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erlang.beam"),
        ),
    ];
    let mut index = format!("{APPLICATION_INDEX_HEADER}\nname=dirty_stop_probe\nversion=1.0.0\n");
    for (path, bytes) in files {
        let hash: String = Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        index.push_str(&format!(
            "file={path}\t{}\t{:o}\t{hash}\n",
            bytes.len(),
            APPLICATION_FILE_MODE
        ));
    }
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::FileOptions::default()
        .last_modified_time(zip::DateTime::default())
        .unix_permissions(APPLICATION_FILE_MODE);
    archive.start_file(".dreamvm/index", options).unwrap();
    archive.write_all(index.as_bytes()).unwrap();
    for (path, bytes) in files {
        archive.start_file(path, options).unwrap();
        archive.write_all(bytes).unwrap();
    }
    let bytes = archive.finish().unwrap().into_inner();
    let app = dreamvm_host_runtime::EmbeddedApplication::from_zip_bytes(
        "dirty_stop_probe",
        "1.0.0",
        bytes,
    )
    .unwrap();
    dreamvm_host_runtime::RuntimeBundle::minimal(
        dreamvm_host_runtime::ApplicationBundle::new([app]).unwrap(),
    )
}

#[test]
fn dropped_dirty_resource_completion_does_not_cancel_or_drop_early() {
    on_scheduler_stack(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .max_blocking_threads(2)
            .enable_all()
            .build()
            .expect("create the bounded dirty-entry proof runtime");
        runtime.block_on(async {
            async fn set_online(
                scheduler: &mut dreamvm_sched::Scheduler,
                owner: &std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
                count: u8,
                deadline: std::time::Instant,
            ) -> Vec<Token> {
                let function = scheduler
                    .atom_table()
                    .intern("runtime_set_dirty_online")
                    .unwrap();
                let entry = scheduler
                    .prepare_selected_direct_entry(function, &[erly_etf::Term::SmallInteger(count)])
                    .unwrap();
                let caller = scheduler.spawn_activated_module(
                    owner.clone(),
                    entry,
                    dreamvm_process::SpawnOpts::default(),
                );
                loop {
                    match scheduler.run_one() {
                        dreamvm_sched::RunResult::Exited(
                            done,
                            dreamvm_sched::SchedulerExitReason::Normal,
                            value,
                        ) if done == caller => return tokens(value),
                        dreamvm_sched::RunResult::Exited(done, reason, _) if done == caller => {
                            panic!("real online setter exits abnormally: {reason:?}")
                        }
                        dreamvm_sched::RunResult::Exception(done, error) if done == caller => {
                            panic!(
                                "real online setter raised: {}",
                                exception_observation(error)
                            )
                        }
                        _ => {}
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "online setter exceeded the existing proof deadline"
                    );
                    tokio::task::yield_now().await;
                }
            }
            let _serial = PROOF_LOCK.lock().await;
            reset_body();
            let _release = ReleaseBody;
            DIRTY_RESOURCE_COMPLETION_DROPS.store(0, std::sync::atomic::Ordering::SeqCst);
            let (scheduler, owner) = initialized().await;
            let mut homes = dreamvm_sched::SchedulerSet::build(scheduler, 2).into_schedulers();
            let mut scheduler = homes.remove(0);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            assert_eq!(
                set_online(&mut scheduler, &owner, 1, deadline).await,
                vec![Token::Small(2)]
            );
            let caller = spawn(&mut scheduler, &owner, "runtime_cancel");
            while !DIRTY_RESOURCE_BODY_STARTED.load(std::sync::atomic::Ordering::Acquire) {
                match scheduler.run_one() {
                    dreamvm_sched::RunResult::Exception(done, error) if done == caller => {
                        panic!(
                            "dirty cancellation fixture raised before body start: {}",
                            exception_observation(error)
                        );
                    }
                    dreamvm_sched::RunResult::Exited(done, reason, _) if done == caller => {
                        panic!("dirty cancellation fixture exited before body start: {reason:?}");
                    }
                    _ => {}
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "dirty body did not start"
                );
                tokio::task::yield_now().await;
            }
            // This real caller reaches the same dirty entry while the existing held
            // callback occupies the only CPU seat. Its body must await seat release.
            let metrics =
                std::sync::Arc::clone(&scheduler.arc_environment().vm_registries.runtime_metrics);
            let callbacks_before_waiter = CALLBACKS.load(std::sync::atomic::Ordering::SeqCst);
            let waiter = spawn(&mut scheduler, &owner, "runtime_admission");
            while metrics.dirty_work_snapshot()[0].queued == 0 {
                match scheduler.run_one() {
                    dreamvm_sched::RunResult::Exception(done, error) if done == waiter => {
                        panic!("seat waiter raised: {}", exception_observation(error))
                    }
                    dreamvm_sched::RunResult::Exited(done, reason, _) if done == waiter => {
                        panic!("seat waiter exited before release: {reason:?}")
                    }
                    _ => {}
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "dirty caller did not reach its seat wait"
                );
                tokio::task::yield_now().await;
            }
            // Let the admitted trap poll its asynchronous seat notification.
            tokio::task::yield_now().await;
            let counts = metrics.dirty_work_snapshot()[0];
            assert_eq!((counts.queued, counts.executing), (1, 1));
            assert_eq!(
                CALLBACKS.load(std::sync::atomic::Ordering::SeqCst),
                callbacks_before_waiter,
                "a queued logical-seat waiter cannot enter its native body"
            );
            let mut waiter_result = None;
            scheduler.terminate_process(&caller, dreamvm_process::ExitReason::Normal);
            assert_eq!(
                DIRTY_RESOURCE_COMPLETION_DROPS.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "running callback retains its resource after caller cancellation"
            );
            DIRTY_RESOURCE_BODY_RELEASE.store(true, std::sync::atomic::Ordering::Release);
            while !DIRTY_RESOURCE_BODY_FINISHED.load(std::sync::atomic::Ordering::Acquire)
                || DIRTY_RESOURCE_COMPLETION_DROPS.load(std::sync::atomic::Ordering::SeqCst) == 0
                || waiter_result.is_none()
            {
                match scheduler.run_one() {
                    dreamvm_sched::RunResult::Exited(
                        done,
                        dreamvm_sched::SchedulerExitReason::Normal,
                        value,
                    ) if done == waiter => {
                        assert!(waiter_result.is_none(), "the waiter returns once");
                        waiter_result = Some(tokens(value));
                    }
                    dreamvm_sched::RunResult::Exited(done, reason, _) if done == waiter => {
                        panic!("released seat waiter exits abnormally: {reason:?}")
                    }
                    dreamvm_sched::RunResult::Exception(done, error) if done == waiter => panic!(
                        "released seat waiter raised: {}",
                        exception_observation(error)
                    ),
                    _ => {}
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "cancelled dirty callback did not retire its last owner"
                );
                tokio::task::yield_now().await;
            }
            assert_eq!(
                DIRTY_RESOURCE_COMPLETION_DROPS.load(std::sync::atomic::Ordering::SeqCst),
                1
            );
            assert_eq!(
                waiter_result.unwrap(),
                vec![
                    Token::Tuple(2),
                    Token::Atom("ok".into()),
                    Token::Tuple(3),
                    Token::Atom("kept".into()),
                    Token::Cons,
                    Token::Small(1),
                    Token::Cons,
                    Token::Small(2),
                    Token::Nil,
                    Token::End,
                    Token::End,
                    Token::Small(41),
                    Token::End,
                    Token::End,
                ]
            );
            assert_eq!(
                CALLBACKS.load(std::sync::atomic::Ordering::SeqCst),
                callbacks_before_waiter + 1,
                "asynchronous seat reacquisition invokes the original body once"
            );
            let counts = metrics.dirty_work_snapshot()[0];
            assert_eq!((counts.queued, counts.executing), (0, 0));
            // One real held callback and this source-free backend barrier occupy both
            // workers. A second real invocation can reserve a seat, but not enter yet.
            assert_eq!(
                set_online(&mut scheduler, &owner, 2, deadline).await,
                vec![Token::Small(1)]
            );
            reset_body();
            let barrier_started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let barrier_release = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            struct ReleaseBackend(std::sync::Arc<std::sync::atomic::AtomicBool>);
            impl Drop for ReleaseBackend {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::Release);
                }
            }
            let _release_backend = ReleaseBackend(std::sync::Arc::clone(&barrier_release));
            let worker_started = std::sync::Arc::clone(&barrier_started);
            let worker_release = std::sync::Arc::clone(&barrier_release);
            let barrier = tokio::task::spawn_blocking(move || {
                worker_started.store(true, std::sync::atomic::Ordering::Release);
                while !worker_release.load(std::sync::atomic::Ordering::Acquire) {
                    std::thread::yield_now();
                }
            });
            while !barrier_started.load(std::sync::atomic::Ordering::Acquire) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "backend barrier did not enter"
                );
                tokio::task::yield_now().await;
            }
            let held = spawn(&mut scheduler, &owner, "runtime_cancel");
            while !DIRTY_RESOURCE_BODY_STARTED.load(std::sync::atomic::Ordering::Acquire) {
                match scheduler.run_one() {
                    dreamvm_sched::RunResult::Exited(done, reason, _) if done == held => {
                        panic!("held entry exits before callback: {reason:?}")
                    }
                    dreamvm_sched::RunResult::Exception(done, error) if done == held => {
                        panic!("held entry raised: {}", exception_observation(error))
                    }
                    _ => {}
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "held callback did not occupy seat zero"
                );
                tokio::task::yield_now().await;
            }
            let before_deferred = CALLBACKS.load(std::sync::atomic::Ordering::SeqCst);
            let counts = metrics.dirty_work_snapshot()[0];
            assert_eq!((counts.queued, counts.executing), (0, 1));
            // Seat zero is running and seat one is free and online, so this
            // caller acquires its logical seat synchronously before worker park.
            let deferred = spawn(&mut scheduler, &owner, "runtime_admission");
            let mut parked_backend = false;
            while !parked_backend {
                match scheduler.run_one() {
                    dreamvm_sched::RunResult::Waiting(done) if done == deferred => {
                        parked_backend = true
                    }
                    dreamvm_sched::RunResult::Exited(done, reason, _) if done == deferred => {
                        panic!("queued worker exits before backend entry: {reason:?}")
                    }
                    dreamvm_sched::RunResult::Exception(done, error) if done == deferred => {
                        panic!("queued worker raised: {}", exception_observation(error))
                    }
                    _ => {}
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "worker submission did not park"
                );
                tokio::task::yield_now().await;
            }
            let counts = metrics.dirty_work_snapshot()[0];
            assert_eq!((counts.queued, counts.executing), (1, 1));
            assert_eq!(
                CALLBACKS.load(std::sync::atomic::Ordering::SeqCst),
                before_deferred
            );
            assert_eq!(
                set_online(&mut scheduler, &owner, 1, deadline).await,
                vec![Token::Small(2)]
            );
            barrier_release.store(true, std::sync::atomic::Ordering::Release);
            tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), barrier)
                .await
                .expect("backend barrier exceeded the proof deadline")
                .expect("backend barrier returned normally");
            let mut parked_again = false;
            while !parked_again {
                match scheduler.run_one() {
                    dreamvm_sched::RunResult::Waiting(done) if done == deferred => {
                        parked_again = true
                    }
                    dreamvm_sched::RunResult::Exited(done, reason, _) if done == deferred => {
                        panic!("offline entry exits before reacquisition: {reason:?}")
                    }
                    dreamvm_sched::RunResult::Exception(done, error) if done == deferred => {
                        panic!("offline entry raised: {}", exception_observation(error))
                    }
                    _ => {}
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "offline worker did not return its deferred receipt"
                );
                tokio::task::yield_now().await;
            }
            // The fixture has no other asynchronous operation. Its second Waiting
            // disposition is the restored deferred worker parking on seat zero.
            assert_eq!(
                CALLBACKS.load(std::sync::atomic::Ordering::SeqCst),
                before_deferred,
                "offline worker entry does not invoke or replay the callback"
            );
            let counts = metrics.dirty_work_snapshot()[0];
            assert_eq!((counts.queued, counts.executing), (1, 1));
            scheduler.terminate_process(&held, dreamvm_process::ExitReason::Normal);
            DIRTY_RESOURCE_BODY_RELEASE.store(true, std::sync::atomic::Ordering::Release);
            let resumed = tokio::time::timeout_at(
                tokio::time::Instant::from_std(deadline),
                run(&mut scheduler, &deferred),
            )
            .await
            .expect("deferred resubmission exceeded the original proof deadline");
            assert_eq!(
                resumed,
                vec![
                    Token::Tuple(2),
                    Token::Atom("ok".into()),
                    Token::Tuple(3),
                    Token::Atom("kept".into()),
                    Token::Cons,
                    Token::Small(1),
                    Token::Cons,
                    Token::Small(2),
                    Token::Nil,
                    Token::End,
                    Token::End,
                    Token::Small(41),
                    Token::End,
                    Token::End
                ]
            );
            assert_eq!(
                CALLBACKS.load(std::sync::atomic::Ordering::SeqCst),
                before_deferred + 1,
                "resubmission enters the original callback exactly once"
            );
            let counts = metrics.dirty_work_snapshot()[0];
            assert_eq!((counts.queued, counts.executing), (0, 0));
        });
    });
}

#[test]
fn saturated_tokio_admission_rejects_rustler_dirty_work_before_effects() {
    // This fixture drives actual BEAM wrappers on the canonical scheduler stack.
    on_scheduler_stack(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .enable_all()
            .build()
            .expect("create production-stack admission runtime");
        runtime.block_on(async {
            let _serial = PROOF_LOCK.lock().await;
            let (mut scheduler, owner) = initialized().await;
            let pool = scheduler
                .arc_environment()
                .vm_registries
                .blocking_pool
                .clone();
            let mut admitted = Vec::new();
            while let Ok(seat) = pool.try_admit_tokio() {
                admitted.push(seat);
            }
            CALLBACKS.store(0, std::sync::atomic::Ordering::SeqCst);
            let caller = spawn(&mut scheduler, &owner, "runtime_admission");
            assert_eq!(
                run(&mut scheduler, &caller).await,
                vec![
                    Token::Tuple(5),
                    Token::Atom("error".into()),
                    Token::Atom("system_limit".into()),
                    Token::Atom("rustler_fallible_consume_timeslice".into()),
                    Token::Cons,
                    Token::Small(0),
                    Token::Nil,
                    Token::End,
                    Token::Small(1),
                    Token::End,
                ]
            );
            assert_eq!(
                CALLBACKS.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "refused worker admission cannot invoke its captured body"
            );
            drop(admitted);
            let caller = spawn(&mut scheduler, &owner, "runtime_sends");
            assert_eq!(
                run(&mut scheduler, &caller).await,
                vec![Token::Atom("ok".into())]
            );
            assert_eq!(
                CALLBACKS.load(std::sync::atomic::Ordering::SeqCst),
                2,
                "later admission invokes fresh bodies after the refused holder retires"
            );
        });
    });
}
