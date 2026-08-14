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
rustler::init!("Elixir.Shim.Smoke");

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

// A dirty NIF: an ordinary Rustler function with a schedule flag and NO token
// parameter. The `#[nif]` lowering synthesizes+ignores the trailing
// `CancelToken` DREAM's dirty `#[bif]` contract requires, so this unmodified
// body compiles. Arity is derived from the *original* signature (1), not the
// synthesized token.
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
    assert_eq!(__DREAM_RUSTLER_MODULE, "Elixir.Shim.Smoke");
}

#[test]
fn dirty_nif_lowers_with_derived_metadata() {
    assert_eq!(HEAVY_SUM_MODULE, "Elixir.Shim.Smoke");
    assert_eq!(HEAVY_SUM_NAME, "heavy_sum");
    // The synthesized token is NOT counted in the BEAM arity.
    assert_eq!(HEAVY_SUM_ARITY, 1);
}

#[test]
fn dirty_semantic_codec_arena_rehydrates_borrowed_and_term_values_off_slot() {
    use dreamvm_error::NativeOutcome;

    let node = erly_symbols::Atom::known("nonode@nohost");
    let reference = dreamvm_term::Term::reference(dreamvm_term::Ref::external(
        erly_symbols::Ref::new(node, 0, &[7, 8, 9]).expect("valid test reference"),
    ));
    let payload = dreamvm_term::Term::binary(vec![1, 2, 3, 4]);
    let source = dreamvm_term::Term::int(42);
    let NativeOutcome::Return(returned) = dirty_semantic_roundtrip_shim(&[
        source.clone(),
        payload.clone(),
        payload.clone(),
        reference.clone(),
    ]) else {
        panic!("dirty semantic call must return directly off-slot");
    };
    let fields = returned.as_tuple().expect("term/binary/reference tuple");
    assert_eq!(fields, &[source, payload, reference]);

    let NativeOutcome::Except(badarg) = dirty_semantic_roundtrip_shim(&[
        dreamvm_term::Term::int(42),
        dreamvm_term::Term::int(0),
        dreamvm_term::Term::binary(vec![]),
        dreamvm_term::Term::reference(dreamvm_term::Ref::external(
            erly_symbols::Ref::new(erly_symbols::Atom::known("nonode@nohost"), 0, &[1])
                .expect("valid test reference"),
        )),
    ]) else {
        panic!("dirty decoder failure must become badarg");
    };
    assert_eq!(
        badarg.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("badarg")
    );
    assert!(
        badarg.synthetic_top_frame.is_none() && badarg.top_frame_error_info.is_none(),
        "Rustler decoder failures keep Rustler's stock bare-badarg semantics"
    );

    let NativeOutcome::Except(raised) = dirty_semantic_raise_shim(&[dreamvm_term::Term::int(19)])
    else {
        panic!("RaiseTerm must use Rustler's semantic exception path");
    };
    assert_eq!(raised.value.as_int(), Some(19));

    let NativeOutcome::Except(panic) = dirty_semantic_panic_shim(&[dreamvm_term::Term::int(1)])
    else {
        panic!("dirty Rustler panics must be contained by the semantic boundary");
    };
    assert_eq!(
        panic.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("nif_panicked")
    );

    let NativeOutcome::Except(atom_error) = dirty_semantic_atom_error_shim(&[]) else {
        panic!("an atom-admitting dirty Error must fail loudly until D2");
    };
    assert_eq!(
        atom_error.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("nif_panicked")
    );

    let NativeOutcome::Except(term_error) = dirty_semantic_term_error_shim(&[]) else {
        panic!("Error::Term must retain its fixed-tag D2 boundary");
    };
    assert_eq!(
        term_error.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("nif_panicked")
    );
}

#[test]
fn repeated_options_use_the_final_name_and_schedule() {
    assert_eq!(FALLIBLE_NORMAL_LAST_NAME, "normal_final");
    assert_eq!(FALLIBLE_NORMAL_LAST_ARITY, 1);

    assert_eq!(DIRTY_IO_LAST_NAME, "dirty_io_final");
    // The synthesized dirty token is not part of the BEAM arity.
    assert_eq!(DIRTY_IO_LAST_ARITY, 1);
}

#[test]
fn fallible_nif_lowers_with_derived_metadata() {
    assert_eq!(CLASSIFY_MODULE, "Elixir.Shim.Smoke");
    assert_eq!(CLASSIFY_NAME, "classify");
    assert_eq!(CLASSIFY_ARITY, 1);
}

#[test]
fn nif_lowers_to_bif_with_derived_metadata() {
    // `#[nif]` derived the BEAM module (from the crate-root const), the name
    // (from the fn ident, unless overridden), and the arity (from the
    // signature) -- the same metadata a spelled-out `#[bif]` would generate.
    assert_eq!(CHECKSUM_MODULE, "Elixir.Shim.Smoke");
    assert_eq!(CHECKSUM_NAME, "checksum");
    assert_eq!(CHECKSUM_ARITY, 1);

    assert_eq!(SCALE_MODULE, "Elixir.Shim.Smoke");
    assert_eq!(SCALE_NAME, "scale_up"); // `name` override honored
    assert_eq!(SCALE_ARITY, 2);
}

#[test]
fn env_is_excluded_from_arity_and_selects_the_env_registration() {
    use dreamvm_error::{
        BifSchedule, DeclaredBifCostKind, NativeAuthoringSurface, ReductionChargeOwner,
    };

    assert_eq!(CONSUME_ONCE_ARITY, 1);
    let registration = inventory::iter::<dreamvm_bif_traits::EnvBifRegistration>
        .into_iter()
        .find(|entry| {
            entry.module == "Elixir.Shim.Smoke"
                && entry.function == "consume_once"
                && entry.arity == 1
        })
        .expect("normal Env NIF registration");
    assert_eq!(registration.cost_model.constant(), Some(1));
    assert_eq!(registration.cost_metadata.schedule, BifSchedule::Normal);
    assert_eq!(
        registration.cost_metadata.charge_owner,
        ReductionChargeOwner::DispatchDescriptorAndBody
    );
    assert_eq!(
        registration.cost_metadata.authoring_surface,
        NativeAuthoringSurface::Rustler
    );
    assert_eq!(
        registration.cost_metadata.declared_cost_kind,
        DeclaredBifCostKind::Literal
    );
    assert_eq!(registration.cost_metadata.declared_cost, Some("1"));
}

#[test]
fn every_normal_call_selects_the_env_pole_even_without_a_source_env() {
    assert_eq!(ECHO_TERM_ARITY, 1);
    assert_eq!(PANIC_WITH_TERM_ARITY, 1);

    let env_entries: Vec<_> = inventory::iter::<dreamvm_bif_traits::EnvBifRegistration>
        .into_iter()
        .filter(|entry| entry.module == "Elixir.Shim.Smoke")
        .map(|entry| entry.function)
        .collect();
    assert!(env_entries.contains(&"echo_term"));
    assert!(env_entries.contains(&"panic_with_term"));
    assert!(env_entries.contains(&"checksum"));
    assert!(env_entries.contains(&"scale_up"));
    assert!(env_entries.contains(&"classify"));
    assert!(env_entries.contains(&"normal_final"));
}

#[test]
fn every_rustler_registration_is_explicit_and_body_owned() {
    use dreamvm_error::{DeclaredBifCostProvenance, NativeAuthoringSurface, ReductionChargeOwner};

    let plain: Vec<_> = inventory::iter::<dreamvm_error::BifRegistration>
        .into_iter()
        .filter(|entry| entry.module == "Elixir.Shim.Smoke")
        .collect();
    assert!(!plain.is_empty());
    for entry in plain {
        assert_eq!(entry.cost_model.constant(), Some(1), "{}", entry.function);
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

#[test]
fn dirty_consume_timeslice_is_a_no_op_in_both_dirty_classes() {
    use dreamvm_error::NativeOutcome;
    use dreamvm_term::ReprView;

    let NativeOutcome::Return(value) = dirty_consume_once_shim(&[dreamvm_term::Term::int(100)])
    else {
        panic!("dirty consume_timeslice must return directly off-slot");
    };
    assert!(matches!(value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "false"));

    let NativeOutcome::Return(value) = dirty_consume_again_shim(&[dreamvm_term::Term::int(100)])
    else {
        panic!("dirty-IO consume_timeslice must return directly off-slot");
    };
    assert!(matches!(value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "false"));
}

#[test]
fn normal_scheduler_query_tracks_only_attributed_generated_dispatch_and_cleans_up() {
    use dreamvm_bif_traits::BifProcess;
    use dreamvm_error::{Exception, NativeOutcome};
    use dreamvm_term::ReprView;

    struct Process;
    impl BifProcess for Process {
        type Ctx<'a> = ();

        fn set_exception(&mut self, _exc: Exception) {}
        fn charge_reductions(&mut self, _cost: u32) {}
        fn apply_fun(
            &mut self,
            _fun_term: &dreamvm_term::Term,
            _args: &[dreamvm_term::Term],
            _ctx: Option<&mut ()>,
        ) -> Result<dreamvm_term::Term, Exception> {
            unreachable!("scheduler query does not apply a fun")
        }
    }

    let node = erly_symbols::Atom::known("nonode@nohost");
    let pid = erly_symbols::Pid::new(node, 1, 0, 0);
    let attributed_pid = dreamvm_term::Pid::external(pid.clone());
    let mut process = Process;
    let mut ctx = ();
    let mut env = dreamvm_bif_traits::Env::new_bif(&mut process, &mut ctx, attributed_pid.clone());

    let NativeOutcome::Return(off_slot) = scheduler_thread_normal_shim(&mut env, &[]) else {
        panic!("direct normal query returns synchronously");
    };
    assert!(matches!(off_slot.view(), ReprView::Atom(atom) if atom.atom().as_str() == "false"));

    dreamvm_resources::async_bif::set_current_pid(attributed_pid);
    let NativeOutcome::Return(attributed) = scheduler_thread_normal_shim(&mut env, &[]) else {
        panic!("attributed normal query returns synchronously");
    };
    assert!(matches!(attributed.view(), ReprView::Atom(atom) if atom.atom().as_str() == "true"));
    assert!(!rustler::thread::is_scheduler_thread());

    let NativeOutcome::Except(panic) =
        panic_with_term_shim(&mut env, &[dreamvm_term::Term::int(1)])
    else {
        panic!("generated normal Rustler panic must be contained");
    };
    assert_eq!(
        panic.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("nif_panicked")
    );
    assert!(!rustler::thread::is_scheduler_thread());
    dreamvm_resources::async_bif::clear_current_pid();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dirty_scheduler_query_is_false_off_slot_and_true_on_both_workers() {
    use dreamvm_error::NativeOutcome;
    use dreamvm_term::ReprView;

    assert!(!rustler::thread::is_scheduler_thread());
    for direct in [
        scheduler_thread_dirty_cpu_shim(&[]),
        scheduler_thread_dirty_io_shim(&[]),
    ] {
        let NativeOutcome::Return(value) = direct else {
            panic!("direct off-slot dirty query must return synchronously");
        };
        assert!(matches!(value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "false"));
    }
    let NativeOutcome::Return(direct_child) = scheduler_thread_dirty_child_shim(&[]) else {
        panic!("direct off-slot dirty child query must return synchronously");
    };
    let direct_child = direct_child.as_tuple().expect("two query results");
    assert!(direct_child.iter().all(
        |value| matches!(value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "false")
    ));

    let atom_table = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
    let exports = std::sync::Arc::new(dreamvm_bif_erlang::ExportRegistry::new());
    let mut table = dreamvm_bif_erlang::BifTable::new();
    table.bind_rustler_dirty_vm(
        std::sync::Arc::clone(&atom_table),
        std::sync::Arc::clone(&exports),
        dreamvm_term::VmIdentityDomain::new(),
    );
    for function in ["scheduler_thread_dirty_cpu", "scheduler_thread_dirty_io"] {
        let bif = table
            .lookup("Elixir.Shim.Smoke", function, 0)
            .expect("generated dirty NIF is registered");
        let outcome = table.dispatch(bif, &[]);
        let NativeOutcome::Trap(completion) = outcome else {
            panic!("admitted dirty query must offload behind a trap");
        };
        let value = completion.await.expect("dirty query worker succeeds");
        assert!(matches!(value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "true"));
        assert!(!rustler::thread::is_scheduler_thread());
    }

    let child = table
        .lookup("Elixir.Shim.Smoke", "scheduler_thread_dirty_child", 0)
        .expect("generated child-query NIF is registered");
    let child_outcome = table.dispatch(child, &[]);
    let NativeOutcome::Trap(completion) = child_outcome else {
        panic!("attributed dirty child query must offload behind a trap");
    };
    let value = completion.await.expect("dirty child query succeeds");
    let values = value.as_tuple().expect("worker and child query tuple");
    assert!(matches!(values[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "true"));
    assert!(matches!(values[1].view(), ReprView::Atom(atom) if atom.atom().as_str() == "false"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dirty_vm_admission_is_bound_exactly_and_direct_calls_stay_unbound() {
    use dreamvm_error::NativeOutcome;
    use dreamvm_term::ReprView;

    let input = dreamvm_term::Term::atom(erly_symbols::Atom::known("ok"));
    let NativeOutcome::Except(unbound) = dirty_vm_ops_shim(std::slice::from_ref(&input)) else {
        panic!("a direct shim must not acquire exact-VM authority");
    };
    assert_eq!(
        unbound.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("nif_panicked")
    );

    let template = dreamvm_bif_erlang::BifTable::new();
    let bif = template
        .lookup("Elixir.Shim.Smoke", "dirty_vm_ops", 1)
        .expect("generated D2 probe is registered");
    let NativeOutcome::Except(missing) = template.dispatch(bif, std::slice::from_ref(&input))
    else {
        panic!("marked table dispatch without a VM binding must fail closed");
    };
    assert_eq!(
        missing.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("rust_panic")
    );

    let closed_atoms = std::sync::Arc::new(dreamvm_atom_table::AtomTable::new(0));
    let first_exports = std::sync::Arc::new(dreamvm_bif_erlang::ExportRegistry::new());
    let mut first = template.clone();
    first.bind_rustler_dirty_vm(
        std::sync::Arc::clone(&closed_atoms),
        first_exports,
        dreamvm_term::VmIdentityDomain::new(),
    );
    let NativeOutcome::Trap(first_completion) = first.dispatch(bif, std::slice::from_ref(&input))
    else {
        panic!("a bound VM admits the dirty worker even when its atom quota is closed");
    };
    assert!(first_completion.await.is_err());
    assert!(closed_atoms.existing("d2_worker_atom").is_none());

    // Clone an already-bound table, then rebind it for another VM. The second
    // dispatch must use the replacement authority, never the first VM's Arc.
    let second_atoms = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
    let second_exports = std::sync::Arc::new(dreamvm_bif_erlang::ExportRegistry::new());
    let mut second = first.clone();
    second.bind_rustler_dirty_vm(
        std::sync::Arc::clone(&second_atoms),
        second_exports,
        dreamvm_term::VmIdentityDomain::new(),
    );

    let mut references = Vec::new();
    for _ in 0..2 {
        let NativeOutcome::Trap(completion) = second.dispatch(bif, std::slice::from_ref(&input))
        else {
            panic!("rebound VM dispatch must trap");
        };
        let returned = completion.await.expect("rebound VM worker succeeds");
        let fields = returned.as_tuple().expect("D2 result tuple");
        assert!(matches!(fields[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "ok"));
        assert!(
            matches!(fields[1].view(), ReprView::Atom(atom) if atom.atom().as_str() == "d2_worker_atom")
        );
        references.push(fields[2].as_reference().expect("fresh reference").clone());
        assert_eq!(fields[3].as_int(), Some(42));
        assert_eq!(fields[4].as_int(), Some(3));
        assert!(
            matches!(fields[5].view(), ReprView::Atom(atom) if atom.atom().as_str() == "d2_trusted_atom")
        );
        assert_eq!(fields[6].as_int(), Some(18));
    }
    assert_ne!(references[0], references[1]);
    assert!(closed_atoms.existing("d2_worker_atom").is_none());
    assert!(second_atoms.existing("d2_worker_atom").is_some());
    assert!(second_atoms.existing("d2_trusted_atom").is_some());
}

struct SmokeDirtyProcessQueries {
    identity_domain: dreamvm_term::VmIdentityDomain,
}

impl dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyProcessQueries for SmokeDirtyProcessQueries {
    fn canonical_local_pid(
        &self,
        pid: &dreamvm_term::Pid,
    ) -> Result<
        Option<dreamvm_term::Pid>,
        dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyProcessQueryError,
    > {
        Ok(pid
            .local_parts(&self.identity_domain)
            .is_some()
            .then(|| pid.clone()))
    }

    fn is_process_alive(
        &self,
        _pid: &dreamvm_term::Pid,
    ) -> Result<bool, dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyProcessQueryError> {
        Ok(true)
    }

    fn whereis_pid(
        &self,
        _name: &erly_symbols::Atom,
    ) -> Result<
        Option<dreamvm_term::Pid>,
        dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyProcessQueryError,
    > {
        Ok(None)
    }
}

fn dirty_resource_capability(
    domain: &std::sync::Arc<dreamvm_resources::NativeResourceDomain>,
    identity_domain: dreamvm_term::VmIdentityDomain,
) -> dreamvm_resources::LoadedResourceCallCapability {
    let mut transaction = dreamvm_resources::NativeResourceTransaction::new(
        "Elixir.Shim.Smoke",
        "dreamvm-rustler-shim-smoke",
    );
    transaction
        .register(
            dreamvm_resources::NativeResourceRegistration::new::<DirtyResource>()
                .with_name("shim-smoke-dirty-resource"),
        )
        .unwrap();
    transaction
        .register(
            dreamvm_resources::NativeResourceRegistration::new::<OtherDirtyResource>()
                .with_name("shim-smoke-other-dirty-resource"),
        )
        .unwrap();
    let resources = std::sync::Arc::new(
        transaction
            .finish()
            .bind_to_domain(std::sync::Arc::clone(domain), "Elixir.Shim.Smoke"),
    );
    dreamvm_resources::LoadedResourceCallCapability::new(
        "Elixir.Shim.Smoke",
        resources,
        identity_domain,
    )
}

fn dirty_resource_table(
    _local_node: &erly_symbols::Atom,
    identity_domain: dreamvm_term::VmIdentityDomain,
) -> dreamvm_bif_erlang::BifTable {
    let mut table = dreamvm_bif_erlang::BifTable::new();
    table.bind_rustler_dirty_vm(
        std::sync::Arc::new(dreamvm_atom_table::AtomTable::default()),
        std::sync::Arc::new(dreamvm_bif_erlang::ExportRegistry::new()),
        identity_domain.clone(),
    );
    table.bind_rustler_dirty_process_queries(std::sync::Arc::new(SmokeDirtyProcessQueries {
        identity_domain,
    }));
    table
}

async fn complete_dirty_resource(
    outcome: dreamvm_error::NativeOutcome,
) -> Result<dreamvm_term::Term, dreamvm_error::Exception> {
    let dreamvm_error::NativeOutcome::Trap(completion) = outcome else {
        panic!("an admitted dirty resource NIF must trap")
    };
    completion.await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admitted_dirty_resources_preserve_codecs_identity_and_final_drop() {
    use std::sync::atomic::Ordering;

    DIRTY_RESOURCE_IDENTITY_DROPS.store(0, Ordering::SeqCst);
    let local_node = erly_symbols::Atom::known("dirty-resource@localhost");
    let domain = std::sync::Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let identity_domain = dreamvm_term::VmIdentityDomain::new();
    let caller = identity_domain
        .mint_pid(17, 0)
        .expect("dirty resource caller pid");
    let capability = dirty_resource_capability(&domain, identity_domain.clone());
    let table = dirty_resource_table(&local_node, identity_domain);

    let constructor = table
        .lookup("Elixir.Shim.Smoke", "dirty_resource_new", 1)
        .unwrap();
    let resource = complete_dirty_resource(table.dispatch_for_process_with_loaded_resource(
        constructor,
        &[dreamvm_term::Term::int(41)],
        &caller,
        capability.clone(),
    ))
    .await
    .expect("dirty resource constructor succeeds");
    let original_reference = resource
        .as_reference()
        .expect("Rustler resource term is a magic reference")
        .clone();
    assert!(resource.magic_payload().is_some());

    for function in ["dirty_resource_read_owned", "dirty_resource_read_borrowed"] {
        let bif = table.lookup("Elixir.Shim.Smoke", function, 1).unwrap();
        let value = complete_dirty_resource(table.dispatch_for_process_with_loaded_resource(
            bif,
            std::slice::from_ref(&resource),
            &caller,
            capability.clone(),
        ))
        .await
        .expect("dirty owned and borrowed resource decoders succeed");
        assert_eq!(value.as_int(), Some(41));
    }

    let echo = table
        .lookup("Elixir.Shim.Smoke", "dirty_resource_echo", 1)
        .unwrap();
    let echoed = complete_dirty_resource(table.dispatch_for_process_with_loaded_resource(
        echo,
        std::slice::from_ref(&resource),
        &caller,
        capability.clone(),
    ))
    .await
    .expect("dirty resource echo succeeds");
    assert_eq!(echoed.as_reference(), Some(&original_reference));
    assert!(echoed.magic_payload().is_some());

    let make_binary = table
        .lookup("Elixir.Shim.Smoke", "dirty_resource_make_binary", 1)
        .unwrap();
    let binary = complete_dirty_resource(table.dispatch_for_process_with_loaded_resource(
        make_binary,
        std::slice::from_ref(&resource),
        &caller,
        capability.clone(),
    ))
    .await
    .expect("dirty resource binary return succeeds");
    assert_eq!(binary.as_binary(), Some(&[41; 128][..]));
    let cloned_binary = binary.clone();
    let read_binary = table
        .lookup("Elixir.Shim.Smoke", "dirty_resource_read_binary", 1)
        .unwrap();
    let value = complete_dirty_resource(table.dispatch_for_process_with_loaded_resource(
        read_binary,
        std::slice::from_ref(&cloned_binary),
        &caller,
        capability.clone(),
    ))
    .await
    .expect("dirty resource decoder accepts its returned binary");
    assert_eq!(value.as_int(), Some(41));

    let wrong = table
        .lookup("Elixir.Shim.Smoke", "dirty_resource_wrong_type", 1)
        .unwrap();
    let error = complete_dirty_resource(table.dispatch_for_process_with_loaded_resource(
        wrong,
        std::slice::from_ref(&resource),
        &caller,
        capability,
    ))
    .await
    .expect_err("wrong dirty resource type is badarg");
    assert_eq!(
        error.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("badarg")
    );

    drop(resource);
    assert_eq!(DIRTY_RESOURCE_IDENTITY_DROPS.load(Ordering::SeqCst), 0);
    drop(echoed);
    drop(binary);
    assert_eq!(DIRTY_RESOURCE_IDENTITY_DROPS.load(Ordering::SeqCst), 0);
    drop(cloned_binary);
    assert_eq!(DIRTY_RESOURCE_IDENTITY_DROPS.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dirty_resources_retain_old_generation_and_reject_replacement_or_foreign_vm() {
    let local_node = erly_symbols::Atom::known("dirty-generation@localhost");
    let domain = std::sync::Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let identity_domain = dreamvm_term::VmIdentityDomain::new();
    let caller = identity_domain
        .mint_pid(23, 0)
        .expect("dirty resource caller pid");
    let old = dirty_resource_capability(&domain, identity_domain.clone());
    old.resources()
        .open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();
    let table = dirty_resource_table(&local_node, identity_domain.clone());
    let constructor = table
        .lookup("Elixir.Shim.Smoke", "dirty_resource_new", 1)
        .unwrap();
    let reader = table
        .lookup("Elixir.Shim.Smoke", "dirty_resource_read_owned", 1)
        .unwrap();
    let resource = complete_dirty_resource(table.dispatch_for_process_with_loaded_resource(
        constructor,
        &[dreamvm_term::Term::int(73)],
        &caller,
        old.clone(),
    ))
    .await
    .unwrap();

    old.resources().unlink_resource_types();
    let replacement = dirty_resource_capability(&domain, identity_domain);
    replacement
        .resources()
        .open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();

    let value = complete_dirty_resource(table.dispatch_for_process_with_loaded_resource(
        reader,
        std::slice::from_ref(&resource),
        &caller,
        old,
    ))
    .await
    .expect("admitted old-generation worker retains exact identity after purge");
    assert_eq!(value.as_int(), Some(73));

    let replacement_error =
        complete_dirty_resource(table.dispatch_for_process_with_loaded_resource(
            reader,
            std::slice::from_ref(&resource),
            &caller,
            replacement,
        ))
        .await
        .expect_err("replacement generation rejects old resource");
    assert_eq!(
        replacement_error
            .value
            .as_atom()
            .map(|atom| atom.atom().as_str()),
        Some("badarg")
    );

    let foreign_domain = std::sync::Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let foreign = dirty_resource_capability(&foreign_domain, dreamvm_term::VmIdentityDomain::new());
    let foreign_error = complete_dirty_resource(table.dispatch_for_process_with_loaded_resource(
        reader,
        std::slice::from_ref(&resource),
        &caller,
        foreign,
    ))
    .await
    .expect_err("another DREAM VM rejects the resource");
    assert_eq!(
        foreign_error
            .value
            .as_atom()
            .map(|atom| atom.atom().as_str()),
        Some("badarg")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_dirty_resource_completion_does_not_cancel_or_drop_early() {
    use std::sync::atomic::Ordering;

    DIRTY_RESOURCE_COMPLETION_DROPS.store(0, Ordering::SeqCst);
    DIRTY_RESOURCE_BODY_STARTED.store(false, Ordering::Release);
    DIRTY_RESOURCE_BODY_RELEASE.store(false, Ordering::Release);
    DIRTY_RESOURCE_BODY_FINISHED.store(false, Ordering::Release);

    let local_node = erly_symbols::Atom::known("dirty-drop@localhost");
    let domain = std::sync::Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let identity_domain = dreamvm_term::VmIdentityDomain::new();
    let caller = identity_domain
        .mint_pid(29, 0)
        .expect("dirty resource caller pid");
    let capability = dirty_resource_capability(&domain, identity_domain.clone());
    let generation = std::sync::Arc::downgrade(capability.resources());
    let table = dirty_resource_table(&local_node, identity_domain);
    let constructor = table
        .lookup("Elixir.Shim.Smoke", "dirty_resource_new", 1)
        .unwrap();
    let resource = complete_dirty_resource(table.dispatch_for_process_with_loaded_resource(
        constructor,
        &[dreamvm_term::Term::int(99)],
        &caller,
        capability.clone(),
    ))
    .await
    .unwrap();
    let hold = table
        .lookup("Elixir.Shim.Smoke", "dirty_resource_hold", 1)
        .unwrap();
    let dreamvm_error::NativeOutcome::Trap(completion) = table
        .dispatch_for_process_with_loaded_resource(
            hold,
            std::slice::from_ref(&resource),
            &caller,
            capability,
        )
    else {
        panic!("dirty resource hold must trap")
    };

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while !DIRTY_RESOURCE_BODY_STARTED.load(Ordering::Acquire) {
        assert!(std::time::Instant::now() < deadline);
        tokio::task::yield_now().await;
    }
    drop(completion);
    drop(resource);
    assert_eq!(DIRTY_RESOURCE_COMPLETION_DROPS.load(Ordering::SeqCst), 0);

    DIRTY_RESOURCE_BODY_RELEASE.store(true, Ordering::Release);
    while !DIRTY_RESOURCE_BODY_FINISHED.load(Ordering::Acquire)
        || DIRTY_RESOURCE_COMPLETION_DROPS.load(Ordering::SeqCst) == 0
        || generation.strong_count() != 0
    {
        assert!(std::time::Instant::now() < deadline);
        tokio::task::yield_now().await;
    }
    assert_eq!(DIRTY_RESOURCE_COMPLETION_DROPS.load(Ordering::SeqCst), 1);
    assert!(
        generation.upgrade().is_none(),
        "completed detached dirty work must release its exact-generation call authority"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admitted_dirty_send_rejects_before_encoder_side_effects() {
    use dreamvm_error::NativeOutcome;

    DIRTY_SEND_ENCODER_RAN.store(false, std::sync::atomic::Ordering::SeqCst);
    let identity_domain = dreamvm_term::VmIdentityDomain::new();
    let caller = identity_domain.mint_pid(7, 0).expect("valid local caller");
    let mut table = dreamvm_bif_erlang::BifTable::new();
    let bif = table
        .lookup("Elixir.Shim.Smoke", "dirty_send_rejected", 1)
        .expect("generated dirty-send probe is registered");
    table.bind_rustler_dirty_vm(
        std::sync::Arc::new(dreamvm_atom_table::AtomTable::default()),
        std::sync::Arc::new(dreamvm_bif_erlang::ExportRegistry::new()),
        identity_domain.clone(),
    );
    table.bind_rustler_dirty_process_queries(std::sync::Arc::new(SmokeDirtyProcessQueries {
        identity_domain,
    }));
    let input = dreamvm_term::Term::pid(caller.clone());

    let NativeOutcome::Trap(completion) =
        table.dispatch_for_process(bif, std::slice::from_ref(&input), &caller)
    else {
        panic!("an admitted dirty-send probe must trap to its worker");
    };
    let error = completion
        .await
        .expect_err("dirty process-query authority must not grant send");
    assert_eq!(
        error.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("nif_panicked")
    );
    assert!(
        !DIRTY_SEND_ENCODER_RAN.load(std::sync::atomic::Ordering::SeqCst),
        "dirty Env::send must reject before invoking the message encoder"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admitted_dirty_queries_route_across_scheduler_homes() {
    use dreamvm_error::NativeOutcome;
    use dreamvm_sched::{Scheduler, SchedulerSet, SpawnOpts};
    use dreamvm_term::{AtomIndex, ReprView};

    let primary = Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    );
    let mut schedulers = SchedulerSet::build_with_home_of(
        primary,
        2,
        std::sync::Arc::new(|pid| (pid.id() as usize) % 2),
    )
    .into_schedulers();

    let caller = schedulers[0]
        .process_table_mut()
        .spawn(SpawnOpts::default());
    let target = schedulers[1]
        .process_table_mut()
        .spawn(SpawnOpts::default());
    let caller_identity = caller.clone();
    let target_identity = target.clone();
    let residency = schedulers[0].migration_override();
    residency
        .prepare_fresh_set(&caller, 0)
        .expect("fresh caller placement")
        .publish();
    residency
        .prepare_fresh_set(&target, 1)
        .expect("fresh target placement")
        .publish();
    assert!(!schedulers[0].process_table().home_is_local(&target));
    assert!(schedulers[1].process_table().home_is_local(&target));

    let name = schedulers[0]
        .atom_table()
        .intern("rustler_dirty_cross_home")
        .unwrap();
    schedulers[1]
        .process_table_mut()
        .register_name(AtomIndex::pack(name.atom().clone(), 0, 0), target.clone())
        .unwrap();

    let bifs = schedulers[0].arc_environment().bifs.bif_table.clone();
    let bif = bifs
        .lookup("Elixir.Shim.Smoke", "dirty_cross_home_queries", 1)
        .expect("generated dirty cross-home probe is registered");
    let input = dreamvm_term::Term::pid(target_identity.clone());
    let NativeOutcome::Trap(completion) =
        bifs.dispatch_for_process(bif, std::slice::from_ref(&input), &caller_identity)
    else {
        panic!("an admitted dirty process-query probe must trap");
    };
    tokio::pin!(completion);
    let returned = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let _ = schedulers[0].run_one();
            let _ = schedulers[1].run_one();
            tokio::select! {
                result = &mut completion => break result,
                () = tokio::task::yield_now() => {}
            }
        }
    })
    .await
    .expect("cross-home dirty query completes")
    .expect("query succeeds");
    let fields = returned.as_tuple().expect("query report tuple");
    assert!(matches!(fields[0].view(), ReprView::Pid(pid) if pid == &caller_identity));
    assert!(matches!(fields[1].view(), ReprView::Atom(atom) if atom.atom().as_str() == "true"));
    assert!(matches!(fields[2].view(), ReprView::Pid(pid) if pid == &target_identity));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admitted_dirty_send_routes_by_caller_home_and_delivers_to_sibling() {
    use dreamvm_error::NativeOutcome;
    use dreamvm_sched::{Scheduler, SchedulerSet, SpawnOpts};
    use dreamvm_term::ReprView;

    let primary = Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    );
    let mut schedulers = SchedulerSet::build_with_home_of(
        primary,
        2,
        std::sync::Arc::new(|pid| (pid.id() as usize) % 2),
    )
    .into_schedulers();

    let caller = schedulers[0]
        .process_table_mut()
        .spawn(SpawnOpts::default());
    let target = schedulers[1]
        .process_table_mut()
        .spawn(SpawnOpts::default());
    let caller_identity = caller.clone();
    let target_identity = target.clone();
    let residency = schedulers[0].migration_override();
    residency
        .prepare_fresh_set(&caller, 0)
        .expect("fresh caller placement")
        .publish();
    residency
        .prepare_fresh_set(&target, 1)
        .expect("fresh target placement")
        .publish();

    let bifs = schedulers[0].arc_environment().bifs.bif_table.clone();
    let bif = bifs
        .lookup("Elixir.Shim.Smoke", "dirty_cross_home_send", 2)
        .expect("generated dirty cross-home send probe is registered");
    let args = [
        dreamvm_term::Term::pid(target_identity),
        dreamvm_term::Term::int(73),
    ];
    let NativeOutcome::Trap(completion) = bifs.dispatch_for_process(bif, &args, &caller_identity)
    else {
        panic!("an admitted dirty send must trap");
    };
    tokio::pin!(completion);
    let returned = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let _ = schedulers[0].run_one();
            let _ = schedulers[1].run_one();
            tokio::select! {
                result = &mut completion => break result,
                () = tokio::task::yield_now() => {}
            }
        }
    })
    .await
    .expect("cross-home dirty send completes")
    .expect("dirty send succeeds");
    assert!(matches!(returned.view(), ReprView::Atom(atom) if atom.atom().as_str() == "true"));

    // The effect was routed to the caller's home, where the shared NIF-send
    // executor reserved the sibling target and posted its ordinary wake.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        let _ = schedulers[1].run_one();
        let received = schedulers[1]
            .process_table()
            .get(&target)
            .expect("target remains live")
            .inbox
            .peek_all();
        if received == vec![dreamvm_term::Term::int(73)] {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sibling target did not ingest the dirty NIF payload"
        );
        tokio::task::yield_now().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admitted_dirty_body_finishes_but_send_rejects_after_caller_starts_exiting() {
    use dreamvm_error::NativeOutcome;
    use dreamvm_process::ExitStatusReason;
    use dreamvm_sched::{Scheduler, SpawnOpts};
    use dreamvm_term::ReprView;

    DIRTY_EXITING_SEND_STARTED.store(false, std::sync::atomic::Ordering::Release);
    DIRTY_EXITING_SEND_RELEASE.store(false, std::sync::atomic::Ordering::Release);
    let mut scheduler = Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    );
    let caller = scheduler.process_table_mut().spawn(SpawnOpts::default());
    let target = scheduler.process_table_mut().spawn(SpawnOpts::default());
    let caller_identity = caller.clone();
    let target_identity = target.clone();
    let bifs = scheduler.arc_environment().bifs.bif_table.clone();
    let bif = bifs
        .lookup("Elixir.Shim.Smoke", "dirty_send_after_release", 1)
        .expect("generated exiting-caller send probe is registered");
    let input = dreamvm_term::Term::pid(target_identity);
    let NativeOutcome::Trap(completion) =
        bifs.dispatch_for_process(bif, std::slice::from_ref(&input), &caller_identity)
    else {
        panic!("an admitted dirty send must trap");
    };
    tokio::pin!(completion);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while !DIRTY_EXITING_SEND_STARTED.load(std::sync::atomic::Ordering::Acquire) {
        let _ = scheduler.run_one();
        assert!(
            std::time::Instant::now() < deadline,
            "dirty send body did not start"
        );
        tokio::task::yield_now().await;
    }
    scheduler
        .process_table_mut()
        .get_mut(&caller)
        .expect("caller remains represented while exiting")
        .transition_to_exiting(ExitStatusReason { is_normal: false });
    DIRTY_EXITING_SEND_RELEASE.store(true, std::sync::atomic::Ordering::Release);

    let returned = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let _ = scheduler.run_one();
            tokio::select! {
                result = &mut completion => break result,
                () = tokio::task::yield_now() => {}
            }
        }
    })
    .await
    .expect("exiting-caller dirty body completes")
    .expect("send failure is an ordinary Rustler bool");
    assert!(matches!(returned.view(), ReprView::Atom(atom) if atom.atom().as_str() == "false"));
    assert!(
        scheduler
            .process_table()
            .get(&target)
            .expect("target remains live")
            .inbox
            .message_is_empty(),
        "an exiting dirty caller must not publish its payload"
    );
}

#[test]
fn admitted_dirty_body_runs_after_its_unpolled_completion_is_dropped() {
    use dreamvm_error::NativeOutcome;

    DIRTY_RUN_TO_COMPLETION_RAN.store(false, std::sync::atomic::Ordering::Release);
    let accounting =
        std::sync::Arc::new(dreamvm_resources::blocking_pool::BlockingPoolAccounting::default());
    let started = std::sync::Arc::new(std::sync::Barrier::new(5));
    let release = std::sync::Arc::new(std::sync::Barrier::new(5));
    for _ in 0..4 {
        let started = std::sync::Arc::clone(&started);
        let release = std::sync::Arc::clone(&release);
        accounting
            .spawn_fallback(dreamvm_resources::cancel::CancelToken::never(), move || {
                started.wait();
                release.wait();
            })
            .expect("fallback worker blocker is admitted");
    }
    started.wait();

    let atom_table = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
    let exports = std::sync::Arc::new(dreamvm_bif_erlang::ExportRegistry::new());
    let mut table = dreamvm_bif_erlang::BifTable::new();
    let bif = table
        .lookup("Elixir.Shim.Smoke", "dirty_run_to_completion", 0)
        .expect("run-to-completion probe is registered");
    let NativeOutcome::Except(missing) = table.dispatch(bif, &[]) else {
        panic!("a marked dirty body without VM binding must fail closed");
    };
    assert_eq!(
        missing.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("rust_panic")
    );
    assert!(
        !DIRTY_RUN_TO_COMPLETION_RAN.load(std::sync::atomic::Ordering::Acquire),
        "missing-binding rejection must happen before the marked body has effects"
    );

    table.bind_rustler_dirty_vm(atom_table, exports, dreamvm_term::VmIdentityDomain::new());
    dreamvm_resources::blocking_pool::set_current(std::sync::Arc::clone(&accounting));
    let NativeOutcome::Trap(completion) = table.dispatch(bif, &[]) else {
        panic!("admitted dirty body must return a trap");
    };
    dreamvm_resources::blocking_pool::clear_current();
    drop(completion);

    release.wait();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !DIRTY_RUN_TO_COMPLETION_RAN.load(std::sync::atomic::Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < deadline,
            "dropping an unpolled Rustler completion must not cancel queued work"
        );
        std::thread::yield_now();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saturated_tokio_admission_rejects_rustler_dirty_work_before_effects() {
    use dreamvm_error::NativeOutcome;

    DIRTY_SATURATION_RAN.store(false, std::sync::atomic::Ordering::Release);
    let accounting =
        std::sync::Arc::new(dreamvm_resources::blocking_pool::BlockingPoolAccounting::default());
    let mut reservations = Vec::new();
    while let Ok(reservation) = accounting.try_admit_tokio() {
        reservations.push(reservation);
    }

    let mut table = dreamvm_bif_erlang::BifTable::new();
    table.bind_rustler_dirty_vm(
        std::sync::Arc::new(dreamvm_atom_table::AtomTable::default()),
        std::sync::Arc::new(dreamvm_bif_erlang::ExportRegistry::new()),
        dreamvm_term::VmIdentityDomain::new(),
    );
    let bif = table
        .lookup("Elixir.Shim.Smoke", "dirty_saturation_probe", 0)
        .expect("saturation probe is registered");

    dreamvm_resources::blocking_pool::set_current(std::sync::Arc::clone(&accounting));
    let outcome = table.dispatch(bif, &[]);
    dreamvm_resources::blocking_pool::clear_current();
    let NativeOutcome::Except(error) = outcome else {
        panic!("saturated Rustler dirty admission must fail synchronously");
    };
    assert_eq!(
        error.value.as_atom().map(|atom| atom.atom().as_str()),
        Some("system_limit")
    );
    assert!(
        !DIRTY_SATURATION_RAN.load(std::sync::atomic::Ordering::Acquire),
        "rejected Rustler dirty work must never run"
    );
    drop(reservations);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_completion_holds_tokio_admission_until_dirty_body_finishes() {
    use dreamvm_error::NativeOutcome;

    struct ReleaseOnDrop;
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            DIRTY_ADMISSION_RELEASE.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    DIRTY_ADMISSION_STARTED.store(false, std::sync::atomic::Ordering::Release);
    DIRTY_ADMISSION_RELEASE.store(false, std::sync::atomic::Ordering::Release);
    DIRTY_ADMISSION_FINISHED.store(false, std::sync::atomic::Ordering::Release);
    let _release_on_drop = ReleaseOnDrop;

    let accounting =
        std::sync::Arc::new(dreamvm_resources::blocking_pool::BlockingPoolAccounting::default());
    let mut reservations = Vec::new();
    while let Ok(reservation) = accounting.try_admit_tokio() {
        reservations.push(reservation);
    }
    reservations
        .pop()
        .expect("the bounded Tokio owner has at least one admission");

    let mut table = dreamvm_bif_erlang::BifTable::new();
    table.bind_rustler_dirty_vm(
        std::sync::Arc::new(dreamvm_atom_table::AtomTable::default()),
        std::sync::Arc::new(dreamvm_bif_erlang::ExportRegistry::new()),
        dreamvm_term::VmIdentityDomain::new(),
    );
    let bif = table
        .lookup("Elixir.Shim.Smoke", "dirty_hold_admission", 0)
        .expect("admission-lifetime probe is registered");
    dreamvm_resources::blocking_pool::set_current(std::sync::Arc::clone(&accounting));
    let NativeOutcome::Trap(completion) = table.dispatch(bif, &[]) else {
        panic!("the final available admission must accept the dirty body");
    };
    dreamvm_resources::blocking_pool::clear_current();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !DIRTY_ADMISSION_STARTED.load(std::sync::atomic::Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < deadline,
            "admitted Rustler dirty body did not start"
        );
        tokio::task::yield_now().await;
    }
    drop(completion);
    assert!(
        accounting.try_admit_tokio().is_err(),
        "caller death must not release a running dirty body's admission"
    );

    DIRTY_ADMISSION_RELEASE.store(true, std::sync::atomic::Ordering::Release);
    while !DIRTY_ADMISSION_FINISHED.load(std::sync::atomic::Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < deadline,
            "released Rustler dirty body did not finish"
        );
        tokio::task::yield_now().await;
    }
    loop {
        if accounting.try_admit_tokio().is_ok() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "dirty body completion did not release its admission"
        );
        tokio::task::yield_now().await;
    }
    drop(reservations);
}
