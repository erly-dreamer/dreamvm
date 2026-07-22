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
    let reference = dreamvm_term::Term::reference(dreamvm_term::Ref::new(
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
        dreamvm_term::Term::reference(dreamvm_term::Ref::new(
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
    let attributed_pid = dreamvm_term::Pid::new(pid.clone());
    let mut process = Process;
    let mut ctx = ();
    let mut env = dreamvm_bif_traits::Env::new_bif(&mut process, &mut ctx, pid);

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

    let node = erly_symbols::Atom::known("nonode@nohost");
    let pid = dreamvm_term::Pid::new(erly_symbols::Pid::new(node, 1, 0, 0));
    for dispatch in [
        scheduler_thread_dirty_cpu_shim as fn(&[dreamvm_term::Term]) -> NativeOutcome,
        scheduler_thread_dirty_io_shim,
    ] {
        dreamvm_resources::async_bif::set_current_pid(pid.clone());
        let outcome = dispatch(&[]);
        dreamvm_resources::async_bif::clear_current_pid();
        let NativeOutcome::Trap(completion) = outcome else {
            panic!("attributed dirty query must offload behind a trap");
        };
        let value = completion.await.expect("dirty query worker succeeds");
        assert!(matches!(value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "true"));
        assert!(!rustler::thread::is_scheduler_thread());
    }

    dreamvm_resources::async_bif::set_current_pid(pid);
    let child_outcome = scheduler_thread_dirty_child_shim(&[]);
    dreamvm_resources::async_bif::clear_current_pid();
    let NativeOutcome::Trap(completion) = child_outcome else {
        panic!("attributed dirty child query must offload behind a trap");
    };
    let value = completion.await.expect("dirty child query succeeds");
    let values = value.as_tuple().expect("worker and child query tuple");
    assert!(matches!(values[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "true"));
    assert!(matches!(values[1].view(), ReprView::Atom(atom) if atom.atom().as_str() == "false"));
}
