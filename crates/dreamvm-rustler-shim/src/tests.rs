use super::*;
use crate::env::{ProcessCapability, SendCapability};
use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;

fn atom(s: &str) -> Arc<SelectedCallTerm> {
    Arc::new(SelectedCallTerm::Atom(
        erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap(),
    ))
}

fn with_term_call(
    _timeslice: &TestTimeslice,
    body: impl for<'call> FnOnce(Env<'call>) -> Term<'call>,
) -> Arc<SelectedCallTerm> {
    let process = AdmissionProcess::new(usize::MAX);
    with_selected_term_call(&process, body)
}

fn with_term_call_capabilities(
    timeslice: &dyn TimesliceCapability,
    process: Option<&dyn ProcessCapability>,
    body: impl for<'call> FnOnce(Env<'call>) -> Term<'call>,
) -> Arc<SelectedCallTerm> {
    let fallback = AdmissionProcess::new(usize::MAX);
    let process = process.unwrap_or(&fallback);
    let outcome = call_arena::with_call_scope_and::<_, CallTerm, _>(
        &(timeslice, process),
        |capabilities, scope, completion| {
            let env = Env {
                timeslice: capabilities.0,
                registration: None,
                reference: None,
                process: Some(capabilities.1),
                send: None,
                resource_binary_domain: None,
                scope: Some(scope),
                process_caller: true,
                call_id: PhantomData,
            };
            let returned = body(env);
            completion
                .promote(returned.root)
                .expect("one fixture return root");
        },
    );
    outcome.promoted.expect("fixture return root")
}

#[derive(Debug, PartialEq, Eq)]
enum TestNifFailure {
    BadArg,
    Panicked,
    Raise(Arc<SelectedCallTerm>),
}

struct TestCallProcess<'a>(&'a dyn ProcessCapability);

impl dreamvm_bif_traits::NifLoadProcessEnv for TestCallProcess<'_> {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        self.0.make_ref()
    }
    fn decode_nif_external_term_selected(
        &mut self,
        _data: &[u8],
        _safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        None
    }
    fn self_pid(&self) -> Option<dreamvm_term::Pid> {
        // Return/atom admission fixtures have capabilities but no caller.
        None
    }
    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.0.local_pid_domain()
    }
    fn intern_atom_utf8(
        &mut self,
        name: &str,
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.0
            .intern_atom_utf8(name)
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }
    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.0
            .intern_atom_latin1(bytes)
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }
    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.0.existing_atom_latin1(bytes)
    }
    fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.0.canonical_local_pid(pid)
    }
    fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
        self.0.is_process_alive(pid)
    }
    fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        self.0.whereis(name)
    }
    fn nif_send_selected(
        &mut self,
        _target: &dreamvm_term::Pid,
        _msg: Arc<SelectedCallTerm>,
    ) -> bool {
        panic!("return fixture does not send")
    }
}

fn with_nif_call_capabilities(
    _timeslice: &TestTimeslice,
    process: Option<&dyn ProcessCapability>,
    _send: Option<&dyn SendCapability>,
    body: impl for<'call> FnOnce(Env<'call>) -> __private::NifReturned<'call>,
) -> Result<Arc<SelectedCallTerm>, TestNifFailure> {
    let fallback = AdmissionProcess::new(usize::MAX);
    let mut process = TestCallProcess(process.unwrap_or(&fallback));
    let mut timeslice = TestInitTimeslice::default();
    match __private::with_selected_nif_call(&mut process, &mut timeslice, &[], |env, _| body(env)) {
        __private::SelectedNifCallOutcome::Return(value) => Ok(value),
        __private::SelectedNifCallOutcome::Raise(value) => Err(TestNifFailure::Raise(value)),
        __private::SelectedNifCallOutcome::BadArg => Err(TestNifFailure::BadArg),
        __private::SelectedNifCallOutcome::Panicked => Err(TestNifFailure::Panicked),
    }
}

fn with_nif_call(
    timeslice: &TestTimeslice,
    body: impl for<'call> FnOnce(Env<'call>) -> __private::NifReturned<'call>,
) -> Result<Arc<SelectedCallTerm>, TestNifFailure> {
    with_nif_call_capabilities(timeslice, None, None, body)
}

fn with_unadmitted_call(
    body: impl for<'call> FnOnce(Env<'call>, &[Term<'call>]) -> __private::NifReturned<'call>,
) -> Result<Arc<SelectedCallTerm>, TestNifFailure> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let outcome = call_arena::with_call_scope_and::<_, CallTerm, _>(
            &TestTimeslice,
            |timeslice, scope, completion| {
                let env = Env {
                    timeslice,
                    registration: None,
                    reference: None,
                    process: None,
                    send: None,
                    resource_binary_domain: None,
                    scope: Some(scope),
                    process_caller: false,
                    call_id: PhantomData,
                };
                match body(env, &[]) {
                    __private::NifReturned::Term(term) => {
                        completion
                            .promote(term.root)
                            .expect("one fixture return root");
                        false
                    }
                    __private::NifReturned::Raise(term) => {
                        completion
                            .promote(term.root)
                            .expect("one fixture raise root");
                        true
                    }
                    __private::NifReturned::BadArg => return None,
                }
                .into()
            },
        );
        let Some(raised) = outcome.body else {
            return Err(TestNifFailure::BadArg);
        };
        let document = outcome.promoted.expect("fixture terminal root");
        if raised {
            Err(TestNifFailure::Raise(document))
        } else {
            Ok(document)
        }
    }))
    .unwrap_or(Err(TestNifFailure::Panicked))
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&'static str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .expect("the panic payload is a string")
}

struct TestTimeslice;

impl TimesliceCapability for TestTimeslice {
    fn consume_timeslice(&self, _percent: i32) -> bool {
        false
    }
}

#[test]
fn direct_term_call_rebrands_and_moves_the_selected_root_out() {
    let bytes: Arc<[u8]> = Arc::from([1, 2, 3, 4]);
    let before = bytes.as_ptr();
    let returned = with_term_call(&TestTimeslice, move |env| {
        let term = Term::from_selected(env, Arc::new(SelectedCallTerm::Binary(bytes)));
        assert!(term.get_env() == env);
        term.in_env(env)
    });
    assert_eq!(returned.binary_bytes().unwrap().as_ptr(), before);
}

#[test]
fn in_env_rejects_distinct_call_arenas_for_terms_and_references() {
    let returned = with_term_call(&TestTimeslice, |outer_env| {
        let reference = Reference(Term::from_selected(
            outer_env,
            Arc::new(SelectedCallTerm::Reference(dreamvm_term::Ref::external(
                erly_symbols::Ref::new(erly_symbols::Atom::known("nonode@nohost"), 0, &[1, 2, 3])
                    .expect("test reference"),
            ))),
        ));
        let term = Term::from_selected(outer_env, Arc::new(SelectedCallTerm::Integer(42.into())));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = call_arena::with_call_scope_and::<_, CallTerm, _>(
                &TestTimeslice,
                |timeslice, scope, _completion| {
                    let inner_env = Env {
                        timeslice,
                        registration: None,
                        reference: None,
                        process: None,
                        send: None,
                        resource_binary_domain: None,
                        scope: Some(scope),
                        process_caller: false,
                        call_id: PhantomData,
                    };
                    let _ = term.in_env(inner_env);
                },
            );
        }));
        let payload = outcome.expect_err("a distinct NIF call arena must reject a term");
        assert_eq!(
            panic_message(payload.as_ref()),
            "rustler::Term::in_env requires the term's own call environment"
        );

        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = call_arena::with_call_scope_and::<_, CallTerm, _>(
                &TestTimeslice,
                |timeslice, scope, _completion| {
                    let inner_env = Env {
                        timeslice,
                        registration: None,
                        reference: None,
                        process: None,
                        send: None,
                        resource_binary_domain: None,
                        scope: Some(scope),
                        process_caller: false,
                        call_id: PhantomData,
                    };
                    let _ = reference.in_env(inner_env);
                },
            );
        }));
        let payload = outcome.expect_err("a distinct NIF call arena must reject a reference");
        assert_eq!(
            panic_message(payload.as_ref()),
            "rustler::Term::in_env requires the term's own call environment"
        );
        term
    });

    assert_eq!(returned.as_ref(), &SelectedCallTerm::Integer(42.into()));
}

#[test]
fn error_debug_matches_rustler() {
    assert_eq!(format!("{:?}", Error::BadArg), "{error, badarg}");
    assert_eq!(format!("{:?}", Error::Atom("missing")), "{error, missing}");
    assert_eq!(format!("{:?}", Error::RaiseAtom("boom")), "throw(boom)");
    assert_eq!(
        format!("{:?}", Error::RaiseTerm(Box::new(1_i64))),
        "throw(<term>)"
    );
    assert_eq!(
        format!("{:?}", Error::Term(Box::new(1_i64))),
        "{error, {:error, <term>}}"
    );
}

#[test]
fn semantic_normal_returns_cover_values_results_errors_binary_and_return() {
    use __private::NifReturnable as _;

    let value = with_nif_call(&TestTimeslice, |env| 42_i64.into_returned(env)).unwrap();
    assert_eq!(value, Arc::new(SelectedCallTerm::Integer((42).into())));

    let value = with_nif_call(&TestTimeslice, |env| {
        Ok::<_, Error>(43_i64).into_returned(env)
    })
    .unwrap();
    assert_eq!(value, Arc::new(SelectedCallTerm::Integer((43).into())));

    let binary = with_nif_call(&TestTimeslice, |env| {
        let mut binary = OwnedBinary::new(3).unwrap();
        binary.as_mut_slice().copy_from_slice(&[1, 2, 3]);
        binary.into_returned(env)
    })
    .unwrap();
    assert!(binary.binary_bytes() == Some([1, 2, 3].as_slice()));

    let returned = with_nif_call(&TestTimeslice, |env| {
        let term = 44_i64.encode(env);
        Return::Term(term).into_returned(env)
    })
    .unwrap();
    assert_eq!(returned, Arc::new(SelectedCallTerm::Integer((44).into())));

    let process = AdmissionProcess::new(1);
    let returned = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
        Return::Error(Error::Atom("returned_atom")).into_returned(env)
    })
    .unwrap();
    assert_eq!(returned, atom("returned_atom"));
    assert!(process.contains("returned_atom"));
}

#[test]
fn ordinary_float_encoders_preserve_enif_make_double_badarg_semantics() {
    use __private::NifReturnable as _;

    for returned in [
        with_nif_call(&TestTimeslice, |env| f64::NAN.into_returned(env)),
        with_nif_call(&TestTimeslice, |env| f64::INFINITY.into_returned(env)),
        with_nif_call(&TestTimeslice, |env| f64::NEG_INFINITY.into_returned(env)),
        with_nif_call(&TestTimeslice, |env| f32::NAN.into_returned(env)),
        with_nif_call(&TestTimeslice, |env| f32::INFINITY.into_returned(env)),
        with_nif_call(&TestTimeslice, |env| f32::NEG_INFINITY.into_returned(env)),
    ] {
        assert_eq!(returned.unwrap_err(), TestNifFailure::BadArg);
    }

    assert_eq!(
        with_nif_call(&TestTimeslice, |env| 1.5_f64.into_returned(env)).unwrap(),
        Arc::new(SelectedCallTerm::Float((1.5_f64).to_bits()))
    );
    assert_eq!(
        with_nif_call(&TestTimeslice, |env| 2.5_f32.into_returned(env)).unwrap(),
        Arc::new(SelectedCallTerm::Float((2.5_f64).to_bits()))
    );

    let process = AdmissionProcess::new(4);
    let raised = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
        let _discarded = f32::NAN.encode(env);
        Error::RaiseAtom("after_nonfinite").into_returned(env)
    })
    .unwrap_err();
    assert_eq!(raised, TestNifFailure::Raise(atom("after_nonfinite")));
}

#[test]
fn semantic_normal_error_variants_match_rustler() {
    use __private::NifReturnable as _;

    let process = AdmissionProcess::new(16);

    let badarg = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
        Error::BadArg.into_returned(env)
    })
    .unwrap_err();
    assert_eq!(badarg, TestNifFailure::BadArg);

    let returned = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
        Error::Atom("not_found").into_returned(env)
    })
    .unwrap();
    assert_eq!(returned, atom("not_found"));

    let raised = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
        Error::RaiseAtom("boom").into_returned(env)
    })
    .unwrap_err();
    assert_eq!(raised, TestNifFailure::Raise(atom("boom")));

    let raised = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
        Error::RaiseTerm(Box::new(45_i64)).into_returned(env)
    })
    .unwrap_err();
    assert_eq!(
        raised,
        TestNifFailure::Raise(Arc::new(SelectedCallTerm::Integer(45.into())))
    );

    let returned = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
        Error::Term(Box::new(46_i64)).into_returned(env)
    })
    .unwrap();
    assert_eq!(
        returned,
        Arc::new(SelectedCallTerm::Tuple(vec![
            atom("error"),
            Arc::new(SelectedCallTerm::Integer((46).into()))
        ]))
    );
}

#[test]
fn semantic_error_atoms_use_rustlers_latin1_and_length_boundary() {
    use __private::NifReturnable as _;

    let process = AdmissionProcess::new(2);
    let latin1 = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
        Error::Atom("ÿ").into_returned(env)
    })
    .unwrap();
    assert!(latin1.atom().is_some_and(|value| value.as_str() == "ÿ"));

    let max: &'static str = Box::leak("x".repeat(255).into_boxed_str());
    assert!(
        with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
            Error::Atom(max).into_returned(env)
        })
        .is_ok()
    );

    for invalid in [
        "Ā",
        Box::leak("x".repeat(256).into_boxed_str()) as &'static str,
    ] {
        let error = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
            Error::Atom(invalid).into_returned(env)
        })
        .unwrap_err();
        assert_eq!(error, TestNifFailure::Panicked);
    }
}

#[test]
fn semantic_normal_boundary_maps_decode_body_and_encode_panics() {
    use __private::NifReturnable as _;

    struct PanicEncoder;
    impl Encoder for PanicEncoder {
        fn encode<'a>(&self, _env: Env<'a>) -> Term<'a> {
            panic!("encode panic")
        }
    }

    for error in [
        with_nif_call(&TestTimeslice, |_env| panic!("decode panic")).unwrap_err(),
        with_nif_call(&TestTimeslice, |_env| panic!("body panic")).unwrap_err(),
        with_nif_call(&TestTimeslice, |env| PanicEncoder.into_returned(env)).unwrap_err(),
    ] {
        assert_eq!(error, TestNifFailure::Panicked);
    }
}

#[test]
fn atom_round_trips_through_the_codec() {
    let a = Atom::from_name("ready").unwrap();
    let returned = with_term_call(&TestTimeslice, |env| {
        // A no-process call cannot fabricate VM atom admission. This
        // helper exercises only an already-rooted incoming atom; live
        // Atom encoding is covered through a process capability below.
        let term = Term::from_selected(env, atom("ready"));
        assert_eq!(term.decode::<Atom>().unwrap(), a);
        term
    });
    assert_eq!(returned, atom("ready"));
}

#[test]
fn atom_partial_eq_term() {
    let a = Atom::from_name("ready").unwrap();
    with_term_call(&TestTimeslice, |env| {
        let ready = Term::from_selected(env, atom("ready"));
        assert!(a == ready);
        assert!(a != Term::from_selected(env, atom("waiting")));
        assert!(a != Term::from_selected(env, Arc::new(SelectedCallTerm::Integer((1).into()))));
        ready
    });
}

#[test]
fn atom_rejects_invalid_names() {
    assert!(Atom::from_name(&"x".repeat(256)).is_err());
}

#[test]
fn hidden_atoms_helper_keeps_the_public_macro_validation_boundary() {
    assert_eq!(
        __private::atom_from_name("ÿ"),
        Atom::from_name("ÿ").unwrap()
    );
    for invalid in ["λ", &"x".repeat(256)] {
        assert!(std::panic::catch_unwind(|| __private::atom_from_name(invalid)).is_err());
    }
}

mod atoms_macro {
    crate::atoms! { ready, custom = "custom.name" }

    #[test]
    fn generates_named_env_free_accessors() {
        assert_eq!(ready().as_str(), "ready");
        assert_eq!(custom().as_str(), "custom.name");
        // Cached: repeated calls return equal atoms.
        assert_eq!(ready(), ready());
    }
}

mod atoms_macro_evaluation {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static FIRST: AtomicUsize = AtomicUsize::new(0);
    static SECOND: AtomicUsize = AtomicUsize::new(0);

    crate::atoms! {
        first = {
            FIRST.fetch_add(1, Ordering::SeqCst);
            "first"
        },
        second = {
            SECOND.fetch_add(1, Ordering::SeqCst);
            "second"
        },
    }

    #[test]
    fn evaluates_all_expressions_once_before_caching_accessors() {
        assert_eq!(FIRST.load(Ordering::SeqCst), 0);
        assert_eq!(SECOND.load(Ordering::SeqCst), 0);

        assert_eq!(second().as_str(), "second");
        assert_eq!(FIRST.load(Ordering::SeqCst), 1);
        assert_eq!(SECOND.load(Ordering::SeqCst), 1);

        assert_eq!(first().as_str(), "first");
        assert_eq!(second().as_str(), "second");
        assert_eq!(FIRST.load(Ordering::SeqCst), 1);
        assert_eq!(SECOND.load(Ordering::SeqCst), 1);
    }
}

mod admitted_atoms {
    crate::atoms! { per_vm_custom = "per_vm.custom" }
}

struct AdmissionProcess {
    admitted: std::sync::Mutex<std::collections::HashSet<String>>,
    capacity: usize,
    domain: dreamvm_bif_traits::LocalPidDomain,
}

impl AdmissionProcess {
    fn new(capacity: usize) -> Self {
        Self {
            admitted: std::sync::Mutex::new(std::collections::HashSet::new()),
            capacity,
            domain: dreamvm_bif_traits::LocalPidDomain::new(),
        }
    }

    fn contains(&self, name: &str) -> bool {
        self.admitted.lock().unwrap().contains(name)
    }
}

impl ReferenceCapability for AdmissionProcess {
    fn make_ref(&self) -> dreamvm_term::Ref {
        panic!("atom-admission test does not mint references")
    }
}

impl ProcessCapability for AdmissionProcess {
    fn pid(&self) -> dreamvm_term::Pid {
        panic!("atom-admission test has no caller pid")
    }

    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.domain.clone()
    }

    fn whereis(&self, _name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        panic!("atom-admission test has no registry")
    }

    fn intern_atom_utf8(&self, name: &str) -> Result<erly_symbols::Atom, ()> {
        let atom = erly_symbols::Atom::from_utf8(name.as_bytes()).map_err(|_| ())?;
        let mut admitted = self.admitted.lock().unwrap();
        if !admitted.contains(name) && admitted.len() == self.capacity {
            return Err(());
        }
        admitted.insert(name.to_owned());
        Ok(atom)
    }

    fn intern_atom_latin1(&self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
        let atom = erly_symbols::Atom::from_latin1(bytes).map_err(|_| ())?;
        self.intern_atom_utf8(atom.as_str())?;
        Ok(atom)
    }

    fn existing_atom_latin1(&self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        let atom = erly_symbols::Atom::from_latin1(bytes).ok()?;
        self.contains(atom.as_str()).then_some(atom)
    }

    fn canonical_local_pid(&self, _pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        panic!("atom-admission test has no process table")
    }

    fn is_process_alive(&self, _pid: &dreamvm_term::Pid) -> bool {
        panic!("atom-admission test has no process table")
    }
}

impl SendCapability for AdmissionProcess {
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.domain.clone()
    }

    fn nif_send_selected(&self, _target: &dreamvm_term::Pid, _msg: Arc<SelectedCallTerm>) -> bool {
        panic!("atom-admission test does not send")
    }
}

fn with_selected_term_call(
    process: &dyn ProcessCapability,
    body: impl for<'call> FnOnce(Env<'call>) -> Term<'call>,
) -> Arc<SelectedCallTerm> {
    let outcome = call_arena::with_call_scope_and::<_, CallTerm, _>(
        &(&TestTimeslice as &dyn TimesliceCapability, process),
        |capabilities, scope, completion| {
            let env = Env {
                timeslice: capabilities.0,
                registration: None,
                reference: None,
                process: Some(capabilities.1),
                send: None,
                resource_binary_domain: None,
                scope: Some(scope),
                process_caller: true,
                call_id: PhantomData,
            };
            let returned = body(env);
            completion
                .promote(returned.root)
                .expect("selected Rustler test selected more than one return root");
        },
    );
    outcome
        .promoted
        .expect("selected Rustler test must promote one root")
}

#[test]
fn selected_call_arena_decodes_integer_and_builds_error_tuple_without_raw_terms() {
    let process = AdmissionProcess::new(2);
    let returned = with_selected_term_call(&process, |env| {
        let load_info = Term::from_selected(
            env,
            Arc::new(SelectedCallTerm::Integer(dreamvm_nif::BigInt::from(42))),
        );
        let value = load_info.decode::<i64>().expect("selected i64 load info");
        let ready = Atom::from_name("ready").expect("static test atom");
        env.error_tuple((ready, value))
    });

    let error = erly_symbols::Atom::from_utf8(b"error").expect("static error atom");
    let ready = erly_symbols::Atom::from_utf8(b"ready").expect("static ready atom");
    assert_eq!(
        returned.as_ref(),
        &SelectedCallTerm::Tuple(vec![
            Arc::new(SelectedCallTerm::Atom(error)),
            Arc::new(SelectedCallTerm::Tuple(vec![
                Arc::new(SelectedCallTerm::Atom(ready)),
                Arc::new(SelectedCallTerm::Integer(dreamvm_nif::BigInt::from(42))),
            ])),
        ])
    );
    assert!(process.contains("error"));
    assert!(process.contains("ready"));
}

#[test]
fn selected_vector_codec_and_list_cells_use_one_flat_document() {
    let process = AdmissionProcess::new(0);
    let returned = with_selected_term_call(&process, |env| {
        let values = vec![7_i64, 8, 9];
        let term = values.encode(env);
        assert_eq!(term.list_length().expect("proper selected list"), 3);
        assert_eq!(term.decode::<Vec<i64>>().expect("selected vector"), values);
        let (head, tail) = term.list_get_cell().expect("first selected cell");
        assert_eq!(head.decode::<i64>().expect("first head"), 7);
        assert_eq!(tail.list_length().expect("remaining selected list"), 2);
        term
    });
    assert_eq!(returned.kind_name(), "cons");
    let (head, tail) = returned.cons_head_tail().expect("first list cell");
    assert_eq!(head.integer_value(), Some(7.into()));
    assert_eq!(tail.kind_name(), "cons");
}

#[test]
fn selected_nif_call_arena_promotes_one_document_and_isolates_panics() {
    let mut external_term = TestExternalTermDecoder::default();
    let mut process = TestInitProcess::new(&mut external_term);
    let mut timeslice = TestInitTimeslice::default();
    let args = [Arc::new(SelectedCallTerm::Integer(42.into()))];
    let calls = std::cell::Cell::new(0_usize);

    let outcome =
        __private::with_selected_nif_call(&mut process, &mut timeslice, &args, |env, argv| {
            calls.set(calls.get() + 1);
            assert!(schedule::consume_timeslice(env, 7));
            let value = argv[0].decode::<i64>().expect("selected lexical argument");
            __private::NifReturned::Term((value, 8_i64).encode(env))
        });
    let __private::SelectedNifCallOutcome::Return(document) = outcome else {
        panic!("selected NIF must return one document");
    };
    assert_eq!(calls.get(), 1);
    assert_eq!(timeslice.consumed, vec![7]);
    assert_eq!(document.tuple_arity(), Some(2));
    assert_eq!(
        document
            .tuple_field(0)
            .and_then(|field| field.integer_value()),
        Some(42.into())
    );

    let badarg = __private::with_selected_nif_call(&mut process, &mut timeslice, &[], |_env, _| {
        __private::NifReturned::BadArg
    });
    assert!(matches!(badarg, __private::SelectedNifCallOutcome::BadArg));

    let panicked =
        __private::with_selected_nif_call(&mut process, &mut timeslice, &[], |_env, _| {
            panic!("selected NIF body panic")
        });
    assert!(matches!(
        panicked,
        __private::SelectedNifCallOutcome::Panicked
    ));
}

#[test]
fn selected_atom_encoding_preserves_canonical_unicode_identity() {
    let process = AdmissionProcess::new(2);
    let latin1 = Atom::from_name("\u{ff}").expect("valid Latin-1 atom");
    let unicode = Atom::from_name("\u{3bb}").expect("valid Unicode atom");
    let expected_latin1 = latin1.clone();
    let expected_unicode = unicode.clone();

    let returned = with_selected_term_call(&process, |env| {
        let latin1_term = latin1.encode(env);
        let unicode_term = unicode.encode(env);
        assert_eq!(expected_latin1, latin1_term);
        assert_eq!(expected_unicode, unicode_term);
        (latin1_term, unicode_term).encode(env)
    });

    assert_eq!(returned.tuple_arity(), Some(2));
    assert_eq!(
        returned
            .tuple_field(0)
            .and_then(|term| term.atom().cloned()),
        Some(expected_latin1.0.clone())
    );
    assert_eq!(
        returned
            .tuple_field(1)
            .and_then(|term| term.atom().cloned()),
        Some(expected_unicode.0.clone())
    );
    assert!(process.contains("\u{ff}"));
    assert!(process.contains("\u{3bb}"));
}

#[cfg(feature = "big_integer")]
#[test]
fn selected_bigint_codec_round_trips_without_a_legacy_term() {
    let process = AdmissionProcess::new(0);
    let value: BigInt = BigInt::from(12_345_678_901_234_567_890_u128) << 64;
    let expected = value.clone();

    let returned = with_selected_term_call(&process, |env| {
        let term = value.encode(env);
        assert_eq!(term.decode::<BigInt>().expect("selected BigInt"), expected);
        term
    });

    assert_eq!(returned.integer_value(), Some(expected));
}

#[test]
fn env_free_atom_accessors_admit_on_each_vm_and_obey_each_quota() {
    let first_vm = AdmissionProcess::new(1);
    let second_vm = AdmissionProcess::new(1);
    let custom = admitted_atoms::per_vm_custom();

    assert!(!first_vm.contains(custom.as_str()));
    assert!(!second_vm.contains(custom.as_str()));

    let first_term = with_term_call_capabilities(&TestTimeslice, Some(&first_vm), |env| {
        custom.clone().to_term(env)
    });
    assert_eq!(first_term, atom("per_vm.custom"));
    assert!(first_vm.contains("per_vm.custom"));
    assert!(!second_vm.contains("per_vm.custom"));

    let second_term = with_term_call_capabilities(&TestTimeslice, Some(&second_vm), |env| {
        custom.clone().to_term(env)
    });
    assert_eq!(second_term, atom("per_vm.custom"));
    assert!(second_vm.contains("per_vm.custom"));

    // Re-encoding an admitted atom succeeds at capacity; a new canonical
    // atom cannot bypass the same VM's atom limit through this shim.
    let repeated = with_term_call_capabilities(&TestTimeslice, Some(&first_vm), |env| {
        custom.clone().to_term(env)
    });
    assert_eq!(repeated, atom("per_vm.custom"));

    use __private::NifReturnable as _;
    let exhausted = with_nif_call_capabilities(&TestTimeslice, Some(&first_vm), None, |env| {
        Error::Atom("another.custom").into_returned(env)
    })
    .unwrap_err();
    assert_eq!(exhausted, TestNifFailure::Panicked);
    assert!(!first_vm.contains("another.custom"));

    // A decoded Unicode atom is a valid BEAM atom even though Rustler's
    // text constructor intentionally accepts only Latin-1. Re-encoding
    // the handle must preserve and admit that existing Unicode name.
    let unicode_vm = AdmissionProcess::new(1);
    let unicode = with_term_call_capabilities(&TestTimeslice, Some(&unicode_vm), |env| {
        let incoming = Term::from_selected(env, atom("λ"));
        incoming.decode::<Atom>().unwrap().to_term(env)
    });
    assert_eq!(unicode, atom("λ"));
    assert!(unicode_vm.contains("λ"));
}

#[cfg(feature = "serde")]
mod serde_tests {
    use super::*;
    use ::serde::de::{MapAccess, Visitor};
    use ::serde::ser::SerializeStruct;
    use ::serde::{Deserialize, Serialize};
    use std::collections::BTreeMap;
    use std::fmt;

    #[derive(Debug, PartialEq)]
    struct Profile<'a> {
        name: &'a str,
        scores: Vec<u64>,
    }

    impl Serialize for Profile<'_> {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: ::serde::Serializer,
        {
            let mut state = serializer.serialize_struct("Elixir.Profile", 2)?;
            state.serialize_field("name", self.name)?;
            state.serialize_field("scores", &self.scores)?;
            state.end()
        }
    }

    impl<'de> Deserialize<'de> for Profile<'de> {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: ::serde::Deserializer<'de>,
        {
            struct ProfileVisitor;

            impl<'de> Visitor<'de> for ProfileVisitor {
                type Value = Profile<'de>;

                fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                    formatter.write_str("an Elixir.Profile struct")
                }

                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: MapAccess<'de>,
                {
                    let mut name = None;
                    let mut scores = None;
                    while let Some(key) = map.next_key::<String>()? {
                        match key.as_str() {
                            "name" => name = Some(map.next_value()?),
                            "scores" => scores = Some(map.next_value()?),
                            _ => {
                                let _: ::serde::de::IgnoredAny = map.next_value()?;
                            }
                        }
                    }
                    Ok(Profile {
                        name: name.ok_or_else(|| ::serde::de::Error::missing_field("name"))?,
                        scores: scores
                            .ok_or_else(|| ::serde::de::Error::missing_field("scores"))?,
                    })
                }
            }

            deserializer.deserialize_struct("Elixir.Profile", &["name", "scores"], ProfileVisitor)
        }
    }

    struct BorrowedBytes<'a>(&'a [u8]);

    impl<'de> Deserialize<'de> for BorrowedBytes<'de> {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: ::serde::Deserializer<'de>,
        {
            struct BytesVisitor;

            impl<'de> Visitor<'de> for BytesVisitor {
                type Value = BorrowedBytes<'de>;

                fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                    formatter.write_str("a borrowed BEAM binary")
                }

                fn visit_borrowed_bytes<E>(self, value: &'de [u8]) -> Result<Self::Value, E>
                where
                    E: ::serde::de::Error,
                {
                    Ok(BorrowedBytes(value))
                }
            }

            deserializer.deserialize_bytes(BytesVisitor)
        }
    }

    #[test]
    fn high_level_serde_table_round_trips_normal_call_shapes_and_borrows() {
        let process = AdmissionProcess::new(16);
        with_term_call_capabilities(&TestTimeslice, Some(&process), |env| {
            for name in ["Elixir.Profile", "name", "scores", "ok"] {
                Atom::from_bytes(env, name.as_bytes()).unwrap();
            }

            let profile = Profile {
                name: "Ada",
                scores: vec![3, 5, 8],
            };
            let profile_term = crate::serde::to_term(env, &profile).unwrap();
            assert_eq!(
                crate::serde::from_term::<Profile<'_>>(profile_term).unwrap(),
                profile
            );

            let result_term = crate::serde::to_term(env, Ok::<_, String>(21_u64)).unwrap();
            assert_eq!(
                crate::serde::from_term::<Result<u64, String>>(result_term).unwrap(),
                Ok(21)
            );

            let map = BTreeMap::from([("left".to_owned(), 1_u64), ("right".to_owned(), 2)]);
            let map_term = crate::serde::to_term(env, &map).unwrap();
            assert_eq!(
                crate::serde::from_term::<BTreeMap<String, u64>>(map_term).unwrap(),
                map
            );

            let none_term = crate::serde::to_term(env, None::<u64>).unwrap();
            assert_eq!(
                crate::serde::from_term::<Option<u64>>(none_term).unwrap(),
                None
            );

            let text_term = crate::serde::to_term(env, "borrowed").unwrap();
            let borrowed: &str = crate::serde::from_term(text_term).unwrap();
            assert_eq!(borrowed, "borrowed");
            let bytes: BorrowedBytes<'_> = crate::serde::from_term(text_term).unwrap();
            assert_eq!(bytes.0, b"borrowed");

            profile_term
        });
    }

    #[test]
    fn serde_errors_and_wrapper_panics_match_rustler() {
        let process = AdmissionProcess::new(8);
        with_term_call_capabilities(&TestTimeslice, Some(&process), |env| {
            assert!(matches!(
                crate::serde::to_term(env, f64::NAN),
                Err(crate::serde::Error::NonFiniteFloat)
            ));
            assert!(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::SerdeTerm(f64::INFINITY).encode(env)
                }))
                .is_err()
            );

            let invalid = Term::from_selected(
                env,
                Arc::new(SelectedCallTerm::Binary(Arc::from(
                    b"not-a-number".to_vec(),
                ))),
            );
            assert!(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    <crate::SerdeTerm<u64>>::decode(invalid)
                }))
                .is_err()
            );

            0_u64.encode(env)
        });
    }

    #[test]
    fn serde_nonfinite_float_taxonomy_matches_nif_return_conversion() {
        use crate::__private::NifReturnable as _;

        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let error = with_nif_call(&TestTimeslice, |env| {
                crate::SerdeTerm(value).into_returned(env)
            })
            .unwrap_err();
            assert_eq!(error, TestNifFailure::BadArg);
        }

        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let error = with_nif_call(&TestTimeslice, |env| {
                crate::SerdeTerm(value).into_returned(env)
            })
            .unwrap_err();
            assert_eq!(error, TestNifFailure::Panicked);
        }

        let error = with_nif_call(&TestTimeslice, |env| {
            let _discarded = f32::NAN.encode(env);
            crate::SerdeTerm(f64::NAN).into_returned(env)
        })
        .unwrap_err();
        assert_eq!(error, TestNifFailure::Panicked);
    }
}

mod invalid_atoms_macro_evaluation {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static BEFORE: AtomicUsize = AtomicUsize::new(0);
    static INVALID: AtomicUsize = AtomicUsize::new(0);
    static AFTER: AtomicUsize = AtomicUsize::new(0);

    crate::atoms! {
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

    #[test]
    fn rejects_non_latin1_at_first_access_and_retries_the_whole_initializer() {
        for expected_attempts in 1..=2 {
            assert!(std::panic::catch_unwind(before).is_err());
            assert_eq!(BEFORE.load(Ordering::SeqCst), expected_attempts);
            assert_eq!(INVALID.load(Ordering::SeqCst), expected_attempts);
            assert_eq!(AFTER.load(Ordering::SeqCst), 0);
        }
    }
}

#[test]
fn built_in_atoms_truthiness_and_one_way_equality_match_rustler() {
    let builtins = [
        (types::atom::nif_panicked(), "nif_panicked"),
        (types::atom::nil(), "nil"),
        (types::atom::undefined(), "undefined"),
        (types::atom::ok(), "ok"),
        (types::atom::error(), "error"),
        (types::atom::badarg(), "badarg"),
        (types::atom::false_(), "false"),
        (types::atom::true_(), "true"),
        (types::atom::__struct__(), "__struct__"),
        (types::atom::first(), "first"),
        (types::atom::last(), "last"),
        (types::atom::step(), "step"),
    ];
    for (value, expected) in builtins {
        assert_eq!(value.as_str(), expected);
    }

    let process = AdmissionProcess::new(16);
    let _ = with_term_call_capabilities(&TestTimeslice, Some(&process), |env| {
        let nil = types::atom::nil().encode(env);
        let empty_list = Term::from_selected(env, Arc::new(SelectedCallTerm::Nil));
        let false_term = types::atom::false_().encode(env);
        let zero = 0_i64.encode(env);
        let ready = Atom::from_name("ready").unwrap();
        let ready_term = ready.clone().encode(env);

        assert!(!types::atom::is_truthy(nil));
        assert!(!types::atom::is_truthy(false_term));
        assert!(types::atom::is_truthy(empty_list));
        assert!(types::atom::is_truthy(zero));
        assert!(ready == ready_term);
        zero
    });
}

#[test]
fn term_internal_hash_preserves_the_rust_hash_contract() {
    struct CaptureU32(Option<u32>);
    impl Hasher for CaptureU32 {
        fn finish(&self) -> u64 {
            u64::from(self.0.unwrap_or_default())
        }
        fn write(&mut self, _: &[u8]) {
            panic!("Rustler Term::hash writes one u32");
        }
        fn write_u32(&mut self, value: u32) {
            assert!(self.0.replace(value).is_none(), "hash writes exactly once");
        }
    }
    fn hash_in_call(construct: impl for<'call> FnOnce(Env<'call>) -> Term<'call>) -> u64 {
        let hash = std::cell::Cell::new(0);
        let _ = with_term_call(&TestTimeslice, |env| {
            let term = construct(env);
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            term.hash(&mut hasher);
            hash.set(hasher.finish());
            assert_eq!(term.hash_internal(7), term.hash_internal(7));
            let mut captured = CaptureU32(None);
            term.hash(&mut captured);
            assert_eq!(captured.0, Some(term.hash_internal(0)));
            term
        });
        hash.get()
    }

    let encoded = hash_in_call(|env| 42_i64.encode(env));
    let reconstructed = hash_in_call(|env| {
        Term::from_selected(env, Arc::new(SelectedCallTerm::Integer(42.into())))
    });
    assert_eq!(encoded, reconstructed);

    let forward =
        hash_in_call(|env| Term::map_from_pairs(env, &[(1_i64, 10_i64), (2, 20)]).unwrap());
    let reverse =
        hash_in_call(|env| Term::map_from_pairs(env, &[(2_i64, 20_i64), (1, 10)]).unwrap());
    assert_eq!(forward, reverse);
}

#[test]
fn owned_binary_allocates_mutates_and_reallocs() {
    let mut bin = OwnedBinary::new(3).unwrap();
    bin.as_mut_slice().copy_from_slice(&[1, 2, 3]);
    assert_eq!(bin.as_slice(), &[1, 2, 3]);
    assert!(bin.realloc(5));
    assert_eq!(bin.as_slice(), &[1, 2, 3, 0, 0]);
    // Encodes as a BEAM binary, not a list.
    assert_eq!(bin.as_slice(), &[1, 2, 3, 0, 0]);
}

#[test]
fn new_binary_mutates_then_freezes_into_binary_or_term() {
    let binary = with_term_call(&TestTimeslice, |env| {
        let mut output = NewBinary::new(env, 4);
        output.as_mut_slice().copy_from_slice(&[1, 2, 3, 4]);
        output[2] = 9;
        assert_eq!(output.as_slice(), &[1, 2, 9, 4]);

        let binary = Binary::from(output);
        assert_eq!(binary.as_slice(), &[1, 2, 9, 4]);
        binary.to_term(env)
    });
    assert!(binary.binary_bytes() == Some([1, 2, 9, 4].as_slice()));

    let term = with_term_call(&TestTimeslice, |env| {
        let mut output = NewBinary::new(env, 4);
        output.copy_from_slice(b"term");
        Term::from(output)
    });
    assert!(term.binary_bytes() == Some(b"term".as_slice()));

    let empty = with_term_call(&TestTimeslice, |env| {
        let output = NewBinary::new(env, 0);
        assert!(output.is_empty());
        Term::from(output)
    });
    assert_eq!(empty.binary_bytes(), Some([].as_slice()));

    let dirty = with_unadmitted_call(|env, _args| {
        let output = NewBinary::new(env, 0);
        __private::NifReturned::Term(Term::from(output))
    })
    .expect("dirty NewBinary uses the worker-local arena");
    assert_eq!(dirty.binary_bytes(), Some([].as_slice()));
}

#[cfg(feature = "big_integer")]
#[test]
fn bigint_round_trips_through_the_codec() {
    let value = BigInt::from(12_345_678_901_234_567_890_u128) * BigInt::from(1_000_000_u64);
    let _ = with_term_call(&TestTimeslice, |env| {
        let term = value.encode(env);
        assert_eq!(term.decode::<BigInt>().unwrap(), value);
        term
    });
}

#[test]
fn local_pid_order_matches_enif_serial_then_number_order() {
    let identity_domain = dreamvm_term::VmIdentityDomain::new();
    let domain = dreamvm_bif_traits::LocalPidDomain::from_vm_domain(identity_domain.clone());
    let lower_serial_higher_number = LocalPid::bound(
        identity_domain.mint_pid(10, 0).expect("local test pid"),
        domain.clone(),
    );
    let higher_serial_lower_number = LocalPid::bound(
        identity_domain.mint_pid(1, 1).expect("local test pid"),
        domain,
    );

    assert!(lower_serial_higher_number < higher_serial_lower_number);
}

struct InitResource;

impl Resource for InitResource {}

fn init_resource_domain() -> std::sync::Arc<dreamvm_resources::NativeResourceDomain> {
    std::sync::Arc::new(dreamvm_resources::NativeResourceDomain::new())
}

struct InitAllocationProbe {
    drops: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Resource for InitAllocationProbe {}

struct InitBinaryProbe {
    bytes: Vec<u8>,
}

impl Resource for InitBinaryProbe {}

impl Drop for InitAllocationProbe {
    fn drop(&mut self) {
        self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[derive(Default)]
struct TestInitTimeslice {
    consumed: Vec<i32>,
}

impl dreamvm_resources::NativeLoadTimeslice for TestInitTimeslice {
    fn consume_timeslice(&mut self, percent: i32) -> bool {
        self.consumed.push(percent);
        true
    }
}

trait TestDocumentDecoder {
    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)>;
}

struct TestReferenceMint {
    next: u32,
    identity_domain: dreamvm_term::VmIdentityDomain,
}

impl TestReferenceMint {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        let id = self.next;
        self.next += 1;
        self.identity_domain
            .mint_ref([id, 0, 0])
            .expect("test initialization reference")
    }
}

struct TestInitProcess<'decoder> {
    references: TestReferenceMint,
    external_term: &'decoder mut dyn TestDocumentDecoder,
    identity_domain: dreamvm_term::VmIdentityDomain,
    caller: dreamvm_term::Pid,
    domain: dreamvm_bif_traits::LocalPidDomain,
    admitted: std::collections::HashSet<String>,
    live: std::collections::HashSet<dreamvm_term::Pid>,
    names: std::collections::HashMap<erly_symbols::Atom, dreamvm_term::Pid>,
    sent: Vec<(dreamvm_term::Pid, Arc<SelectedCallTerm>)>,
}

impl<'decoder> TestInitProcess<'decoder> {
    fn new(external_term: &'decoder mut dyn TestDocumentDecoder) -> Self {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let caller = identity_domain.mint_pid(1, 0).expect("test caller pid");
        Self {
            references: TestReferenceMint {
                next: 1,
                identity_domain: identity_domain.clone(),
            },
            external_term,
            caller: caller.clone(),
            domain: dreamvm_bif_traits::LocalPidDomain::from_vm_domain(identity_domain.clone()),
            identity_domain,
            admitted: std::collections::HashSet::new(),
            live: std::collections::HashSet::from([caller]),
            names: std::collections::HashMap::new(),
            sent: Vec::new(),
        }
    }

    fn add_named_process(&mut self, name: &str, id: u32) -> dreamvm_term::Pid {
        let atom = erly_symbols::Atom::from_utf8(name.as_bytes()).expect("test atom");
        self.admitted.insert(name.to_owned());
        let pid = self
            .identity_domain
            .mint_pid(id, 0)
            .expect("named test process pid");
        self.live.insert(pid.clone());
        self.names.insert(atom, pid.clone());
        pid
    }
}

impl dreamvm_bif_traits::NifLoadProcessEnv for TestInitProcess<'_> {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        self.references.make_ref()
    }

    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        self.external_term
            .decode_nif_external_term_selected(data, safe)
    }

    fn self_pid(&self) -> Option<dreamvm_term::Pid> {
        Some(self.caller.clone())
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.domain.clone()
    }

    fn intern_atom_utf8(
        &mut self,
        name: &str,
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        let atom = erly_symbols::Atom::from_utf8(name.as_bytes())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)?;
        self.admitted.insert(name.to_owned());
        Ok(atom)
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        let atom = erly_symbols::Atom::from_latin1(bytes)
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)?;
        self.admitted.insert(atom.as_str().to_owned());
        Ok(atom)
    }

    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        let atom = erly_symbols::Atom::from_latin1(bytes).ok()?;
        self.admitted.contains(atom.as_str()).then_some(atom)
    }

    fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.domain.contains(pid).then(|| pid.clone())
    }

    fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
        self.live.contains(pid)
    }

    fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        self.names.get(name).cloned()
    }

    fn nif_send_selected(
        &mut self,
        target: &dreamvm_term::Pid,
        msg: Arc<SelectedCallTerm>,
    ) -> bool {
        if !self.live.contains(&self.caller) || !self.live.contains(target) {
            return false;
        }
        self.sent.push((target.clone(), msg));
        true
    }
}

#[derive(Default)]
struct TestExternalTermDecoder {
    safe_flags: Vec<bool>,
}

impl TestDocumentDecoder for TestExternalTermDecoder {
    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        self.safe_flags.push(safe);
        (data == [131, 97, 42, 0]).then(|| (Arc::new(SelectedCallTerm::Integer(42.into())), 3))
    }
}

struct RealExternalTermDecoder {
    atoms: dreamvm_atom_table::AtomTable,
    identity_domain: dreamvm_term::VmIdentityDomain,
}

impl Default for RealExternalTermDecoder {
    fn default() -> Self {
        Self {
            atoms: dreamvm_atom_table::AtomTable::default(),
            identity_domain: dreamvm_term::VmIdentityDomain::new(),
        }
    }
}

impl TestDocumentDecoder for RealExternalTermDecoder {
    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        dreamvm_bif_erlang::decode_nif_external_term_selected(
            data,
            safe,
            &self.atoms,
            None,
            &self.identity_domain,
        )
    }
}

#[derive(Default)]
struct PersistentTestExternalTermDecoder {
    admitted_inputs: Vec<Vec<u8>>,
}

impl TestDocumentDecoder for PersistentTestExternalTermDecoder {
    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        if safe && !self.admitted_inputs.iter().any(|known| known == data) {
            return None;
        }
        if !safe && !self.admitted_inputs.iter().any(|known| known == data) {
            self.admitted_inputs.push(data.to_vec());
        }
        Some((Arc::new(SelectedCallTerm::Integer(42.into())), data.len()))
    }
}

fn small_utf8_atom_etf(name: &str) -> Vec<u8> {
    assert!(name.len() <= u8::MAX as usize);
    let mut bytes = vec![131, 119, name.len() as u8];
    bytes.extend_from_slice(name.as_bytes());
    bytes
}

fn deep_unary_tuple_etf(depth: usize, leaf: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(1 + depth * 2 + leaf.len());
    bytes.push(131);
    for _ in 0..depth {
        bytes.extend_from_slice(&[104, 1]);
    }
    bytes.extend_from_slice(leaf);
    bytes
}

struct TestDecodeTimeslice<'decoder> {
    decoder: RefCell<&'decoder mut dyn TestDocumentDecoder>,
}

impl TimesliceCapability for TestDecodeTimeslice<'_> {
    fn consume_timeslice(&self, _percent: i32) -> bool {
        false
    }

    fn decode_external_term_selected(
        &self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        self.decoder
            .borrow_mut()
            .decode_nif_external_term_selected(data, safe)
    }
}

#[allow(unsafe_code)]
#[test]
fn init_callback_receives_load_info_registration_timeslice_and_process_env() {
    let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = TestExternalTermDecoder::default();
    let mut process = TestInitProcess::new(&mut external_term);
    let loaded = __private::run_selected_init_callback(
        &mut transaction,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        dreamvm_bif_traits::NifLoadTermDocument::scalar(
            dreamvm_bif_traits::NifLoadTermNodeKind::Small(42),
        ),
        |env, load_info| {
            assert!(thread::is_scheduler_thread());
            assert_eq!(
                load_info.selected(),
                &Arc::new(SelectedCallTerm::Integer((42).into()))
            );
            let (safe_term, safe_used) = env.binary_to_term(&[131, 97, 42, 0]).unwrap();
            assert_eq!(
                safe_term.selected(),
                &Arc::new(SelectedCallTerm::Integer((42).into()))
            );
            assert_eq!(safe_used, 3);
            let (trusted_term, trusted_used) =
                unsafe { env.binary_to_term_trusted(&[131, 97, 42, 0]) }.unwrap();
            assert_eq!(
                trusted_term.selected(),
                &Arc::new(SelectedCallTerm::Integer((42).into()))
            );
            assert_eq!(trusted_used, 3);
            env.register::<InitResource>().unwrap();
            assert!(schedule::consume_timeslice(env, 17));
            let first = env.make_ref();
            let second = env.make_ref();
            assert!(first.is_ref());
            assert!(first != second);
            assert!(Reference::try_from(Term::from(first)).unwrap() == first);
            true
        },
    );
    assert!(loaded);
    assert!(!thread::is_scheduler_thread());
    assert_eq!(timeslice.consumed, vec![17]);
    assert_eq!(process.references.next, 3);
    drop(process);
    assert_eq!(external_term.safe_flags, vec![true, false]);
    assert!(
        transaction
            .finish()
            .contains_name(std::any::type_name::<InitResource>())
    );
}

#[test]
fn selected_init_callback_receives_source_free_load_info() {
    let document = dreamvm_bif_traits::NifLoadTermDocument::scalar(
        dreamvm_bif_traits::NifLoadTermNodeKind::Small(42),
    );
    let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = TestExternalTermDecoder::default();
    let mut process = TestInitProcess::new(&mut external_term);

    let loaded = __private::run_selected_init_callback(
        &mut transaction,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        document,
        |env, load_info| {
            assert!(thread::is_scheduler_thread());
            assert_eq!(
                load_info.decode::<i64>().expect("selected i64 load info"),
                42
            );
            env.register::<InitResource>().unwrap();
            assert!(schedule::consume_timeslice(env, 11));
            true
        },
    );

    assert!(loaded);
    assert!(!thread::is_scheduler_thread());
    assert_eq!(timeslice.consumed, vec![11]);
    assert!(
        transaction
            .finish()
            .contains_name(std::any::type_name::<InitResource>())
    );
}

#[allow(unsafe_code)]
#[test]
fn binary_to_term_forwards_safe_and_trusted_modes_and_roots_the_result() {
    let mut decoder = TestExternalTermDecoder::default();
    let capability = TestDecodeTimeslice {
        decoder: RefCell::new(&mut decoder),
    };
    let returned = with_term_call_capabilities(&capability, None, |env| {
        let (safe_term, safe_used) = env.binary_to_term(&[131, 97, 42, 0]).unwrap();
        assert_eq!(
            safe_term.selected(),
            &Arc::new(SelectedCallTerm::Integer((42).into()))
        );
        assert_eq!(safe_used, 3);
        let (trusted_term, trusted_used) =
            unsafe { env.binary_to_term_trusted(&[131, 97, 42, 0]) }.unwrap();
        assert_eq!(trusted_used, 3);
        trusted_term
    });
    assert_eq!(returned, Arc::new(SelectedCallTerm::Integer((42).into())));
    assert_eq!(decoder.safe_flags, vec![true, false]);
}

#[allow(unsafe_code)]
#[test]
fn binary_to_term_safe_and_trusted_defaults_accept_deep_etf_on_a_small_stack() {
    const DEPTH: usize = 20_000;
    let bytes = deep_unary_tuple_etf(DEPTH, &[97, 42]);

    std::thread::Builder::new()
        .name("deep-rustler-env-etf".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let mut decoder = RealExternalTermDecoder::default();
            let capability = TestDecodeTimeslice {
                decoder: RefCell::new(&mut decoder),
            };
            let returned = with_term_call_capabilities(&capability, None, |env| {
                let (safe, safe_used) = env
                    .binary_to_term(&bytes)
                    .expect("safe Env decode has no default depth ceiling");
                assert_eq!(safe_used, bytes.len());
                let _ = safe;

                let (trusted, trusted_used) = unsafe {
                    env.binary_to_term_trusted(&bytes)
                        .expect("trusted Env decode has no default depth ceiling")
                };
                assert_eq!(trusted_used, bytes.len());
                trusted
            });
            drop(returned);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[allow(unsafe_code)]
#[test]
fn binary_to_term_is_loudly_gated_in_unadmitted_direct_dirty_calls() {
    let safe = with_unadmitted_call(|env, _args| {
        let _ = env.binary_to_term(&[131, 97, 42]);
        __private::NifReturned::BadArg
    })
    .expect_err("dirty ETF decoding needs the VM decoder capability");
    assert_eq!(safe, TestNifFailure::Panicked);

    let trusted = with_unadmitted_call(|env, _args| unsafe {
        let _ = env.binary_to_term_trusted(&[131, 97, 42]);
        __private::NifReturned::BadArg
    })
    .expect_err("trusted dirty ETF decoding needs the VM decoder capability");
    assert_eq!(trusted, TestNifFailure::Panicked);
}

#[test]
fn init_callback_panic_is_a_load_veto() {
    let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = TestExternalTermDecoder::default();
    let mut process = TestInitProcess::new(&mut external_term);
    assert!(!__private::run_selected_init_callback(
        &mut transaction,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        dreamvm_bif_traits::NifLoadTermDocument::scalar(
            dreamvm_bif_traits::NifLoadTermNodeKind::Nil
        ),
        |_env, _load_info| panic!("load callback panic"),
    ));
    assert!(!thread::is_scheduler_thread());
}

#[test]
fn init_callback_ignores_a_discarded_badarg_when_it_accepts_the_load() {
    let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = TestExternalTermDecoder::default();
    let mut process = TestInitProcess::new(&mut external_term);
    assert!(__private::run_selected_init_callback(
        &mut transaction,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        dreamvm_bif_traits::NifLoadTermDocument::scalar(
            dreamvm_bif_traits::NifLoadTermNodeKind::Nil
        ),
        |env, _load_info| {
            let _discarded = f32::NAN.encode(env);
            true
        },
    ));
    assert!(!thread::is_scheduler_thread());
}

#[test]
fn load_callback_resource_allocation_is_vetoed_without_leaking_attempt_state() {
    use dreamvm_resources::{
        LoadedResourceCallCapability, NativeResourceDomain, NativeResourceRegistration,
        with_loaded_resource_call,
    };

    let mut outer_transaction =
        dreamvm_resources::NativeResourceTransaction::new("mod", "outer-owner");
    outer_transaction
        .register(NativeResourceRegistration::new::<InitAllocationProbe>())
        .unwrap();
    let outer_set = std::sync::Arc::new(
        outer_transaction
            .finish()
            .bind_to_domain(std::sync::Arc::new(NativeResourceDomain::new()), "mod"),
    );
    outer_set.open_resource_types().unwrap();
    assert!(outer_set.lease_for::<InitAllocationProbe>().is_some());
    let outer_capability = LoadedResourceCallCapability::new(
        "mod",
        std::sync::Arc::clone(&outer_set),
        dreamvm_term::VmIdentityDomain::new(),
    );

    let drops = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let constructor_panicked = std::cell::Cell::new(false);
    let mut rejected = dreamvm_resources::NativeResourceTransaction::new("mod", "attempt-owner");
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = TestExternalTermDecoder::default();
    let mut process = TestInitProcess::new(&mut external_term);

    let loaded = with_loaded_resource_call(Some(outer_capability), || {
        let loaded = __private::run_selected_init_callback(
            &mut rejected,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            dreamvm_bif_traits::NifLoadTermDocument::scalar(
                dreamvm_bif_traits::NifLoadTermNodeKind::Nil,
            ),
            |env, _load_info| {
                env.register::<InitAllocationProbe>().unwrap();
                let attempted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _allocation = ResourceArc::new(InitAllocationProbe {
                        drops: std::sync::Arc::clone(&drops),
                    });
                }));
                constructor_panicked.set(attempted.is_err());
                // User code caught the constructor panic and explicitly
                // accepts, but the sticky initialization violation must
                // still veto the load.
                true
            },
        );
        assert!(
            dreamvm_resources::current_loaded_resource_call().is_some(),
            "the rejected initialization callback must restore outer call authority"
        );
        loaded
    });

    assert!(
        !loaded,
        "allocation during initialization must veto the load"
    );
    assert!(constructor_panicked.get());
    assert_eq!(
        drops.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the rejected constructor payload must drop exactly once"
    );
    assert!(dreamvm_resources::current_loaded_resource_call().is_none());

    let rejected = std::sync::Arc::new(rejected.finish());
    assert!(rejected.contains_name(std::any::type_name::<InitAllocationProbe>()));
    assert!(!rejected.is_bound());
    assert!(rejected.lease_for::<InitAllocationProbe>().is_none());
    assert!(!rejected.is_resource_type_searchable(std::any::type_name::<InitAllocationProbe>()));
    drop(rejected);

    // The sticky shim scope is gone after rejection, so an independent
    // registration can proceed. Same-VM abort/retry is covered by the
    // code-server lifecycle tests.
    let mut subsequent =
        dreamvm_resources::NativeResourceTransaction::new("mod", "subsequent-owner");
    assert!(__private::run_selected_init_callback(
        &mut subsequent,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        dreamvm_bif_traits::NifLoadTermDocument::scalar(
            dreamvm_bif_traits::NifLoadTermNodeKind::Nil
        ),
        |env, _load_info| {
            env.register::<InitAllocationProbe>().unwrap();
            true
        },
    ));
    let subsequent = std::sync::Arc::new(
        subsequent
            .finish()
            .bind_to_domain(std::sync::Arc::new(NativeResourceDomain::new()), "mod"),
    );
    subsequent.open_resource_types().unwrap();
    assert!(subsequent.is_resource_type_searchable(std::any::type_name::<InitAllocationProbe>()));
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn initialization_env_accepts_same_vm_and_rejects_foreign_before_selector() {
    use dreamvm_resources::{
        LoadedResourceCallCapability, NativeResourceDomain, NativeResourceRegistration,
        with_loaded_resource_call,
    };

    let outer_domain = std::sync::Arc::new(NativeResourceDomain::new());
    let mut outer_transaction =
        dreamvm_resources::NativeResourceTransaction::new("mod", "outer-owner");
    outer_transaction
        .register(NativeResourceRegistration::new::<InitBinaryProbe>())
        .unwrap();
    let outer_set = std::sync::Arc::new(
        outer_transaction
            .finish()
            .bind_to_domain(std::sync::Arc::clone(&outer_domain), "mod"),
    );
    outer_set.open_resource_types().unwrap();
    let outer_capability = LoadedResourceCallCapability::new(
        "mod",
        std::sync::Arc::clone(&outer_set),
        dreamvm_term::VmIdentityDomain::new(),
    );
    let resource = with_loaded_resource_call(Some(outer_capability.clone()), || {
        ResourceArc::new(InitBinaryProbe {
            bytes: vec![1, 2, 3],
        })
    });

    let foreign_domain = std::sync::Arc::new(NativeResourceDomain::new());
    let mut foreign_transaction =
        dreamvm_resources::NativeResourceTransaction::new("mod", "foreign-owner");
    foreign_transaction
        .register(NativeResourceRegistration::new::<InitBinaryProbe>())
        .unwrap();
    let foreign_set = std::sync::Arc::new(
        foreign_transaction
            .finish()
            .bind_to_domain(foreign_domain, "mod"),
    );
    foreign_set.open_resource_types().unwrap();
    let foreign_capability = LoadedResourceCallCapability::new(
        "mod",
        foreign_set,
        dreamvm_term::VmIdentityDomain::new(),
    );
    let foreign_resource = with_loaded_resource_call(Some(foreign_capability), || {
        ResourceArc::new(InitBinaryProbe {
            bytes: vec![4, 5, 6],
        })
    });

    let same_vm_selector_calls = std::sync::atomic::AtomicUsize::new(0);
    let foreign_selector_calls = std::sync::atomic::AtomicUsize::new(0);
    let foreign_denied = std::cell::Cell::new(false);
    let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "attempt-owner");
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = TestExternalTermDecoder::default();
    let mut process = TestInitProcess::new(&mut external_term);

    let loaded = with_loaded_resource_call(Some(outer_capability), || {
        let loaded = __private::run_selected_init_callback(
            &mut transaction,
            &outer_domain,
            &mut timeslice,
            &mut process,
            dreamvm_bif_traits::NifLoadTermDocument::scalar(
                dreamvm_bif_traits::NifLoadTermNodeKind::Nil,
            ),
            |env, _load_info| {
                env.register::<InitBinaryProbe>().unwrap();
                let binary = resource.make_binary(env, |resource| {
                    same_vm_selector_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    resource.bytes.as_slice()
                });
                assert_eq!(binary.as_slice(), &[1, 2, 3]);

                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = foreign_resource.make_binary(env, |resource| {
                        foreign_selector_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        resource.bytes.as_slice()
                    });
                }));
                foreign_denied.set(result.is_err());
                true
            },
        );
        assert!(dreamvm_resources::current_loaded_resource_call().is_some());
        loaded
    });

    assert!(loaded);
    assert!(foreign_denied.get());
    assert_eq!(
        same_vm_selector_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        foreign_selector_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(dreamvm_resources::current_loaded_resource_call().is_none());
}

#[allow(unsafe_code)]
#[test]
fn trusted_decoder_state_survives_explicit_init_veto_while_resources_stay_unpublished() {
    let name = "rustler_init_veto_atom_xyzzy";
    let bytes = small_utf8_atom_etf(name);
    let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = PersistentTestExternalTermDecoder::default();

    // This shim-level seam test proves that decoder state is independent
    // from the resource transaction. The real validated atom-table
    // admission semantics are covered in dreamvm-bif-erlang.
    assert!(
        TestDocumentDecoder::decode_nif_external_term_selected(&mut external_term, &bytes, true,)
            .is_none()
    );

    let mut process = TestInitProcess::new(&mut external_term);
    assert!(!__private::run_selected_init_callback(
        &mut transaction,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        dreamvm_bif_traits::NifLoadTermDocument::scalar(
            dreamvm_bif_traits::NifLoadTermNodeKind::Nil
        ),
        |env, _load_info| {
            env.register::<InitResource>().unwrap();
            assert!(unsafe { env.binary_to_term_trusted(&bytes) }.is_some());
            false
        },
    ));
    drop(process);

    assert!(
        TestDocumentDecoder::decode_nif_external_term_selected(&mut external_term, &bytes, true,)
            .is_some()
    );
    let staged = std::sync::Arc::new(transaction.finish());
    assert!(staged.contains_name(std::any::type_name::<InitResource>()));
    assert!(!staged.is_resource_type_searchable(std::any::type_name::<InitResource>()));
}

#[allow(unsafe_code)]
#[test]
fn trusted_decoder_state_survives_panicking_init_veto_while_resources_stay_unpublished() {
    let name = "rustler_init_panic_atom_xyzzy";
    let bytes = small_utf8_atom_etf(name);
    let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = PersistentTestExternalTermDecoder::default();

    assert!(
        TestDocumentDecoder::decode_nif_external_term_selected(&mut external_term, &bytes, true,)
            .is_none()
    );

    let mut process = TestInitProcess::new(&mut external_term);
    assert!(!__private::run_selected_init_callback(
        &mut transaction,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        dreamvm_bif_traits::NifLoadTermDocument::scalar(
            dreamvm_bif_traits::NifLoadTermNodeKind::Nil
        ),
        |env, _load_info| {
            env.register::<InitResource>().unwrap();
            assert!(unsafe { env.binary_to_term_trusted(&bytes) }.is_some());
            panic!("load callback panic after trusted decode")
        },
    ));
    drop(process);

    assert!(
        TestDocumentDecoder::decode_nif_external_term_selected(&mut external_term, &bytes, true,)
            .is_some()
    );
    let staged = std::sync::Arc::new(transaction.finish());
    assert!(staged.contains_name(std::any::type_name::<InitResource>()));
    assert!(!staged.is_resource_type_searchable(std::any::type_name::<InitResource>()));
}

#[test]
fn make_ref_is_loudly_gated_in_unadmitted_direct_dirty_environments() {
    let dirty = with_unadmitted_call(|env, _args| {
        let _ = env.make_ref();
        __private::NifReturned::BadArg
    })
    .expect_err("dirty make_ref needs the VM reference-mint capability");
    assert_eq!(dirty, TestNifFailure::Panicked);
}

#[test]
fn whereis_pid_is_loudly_gated_in_unadmitted_dirty_environments() {
    let dirty = with_unadmitted_call(|env, _args| {
        let _ = env.whereis_pid(Atom::from_name("missing").unwrap());
        __private::NifReturned::BadArg
    })
    .expect_err("dirty whereis needs the VM process capability");
    assert_eq!(dirty, TestNifFailure::Panicked);
}

#[test]
fn process_bound_init_env_supports_atoms_pids_liveness_names_and_error_tuple() {
    let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = TestExternalTermDecoder::default();
    let mut process = TestInitProcess::new(&mut external_term);
    let caller = process.caller.clone();
    let named = process.add_named_process("init_receiver", 2);
    let foreign_domain = dreamvm_bif_traits::LocalPidDomain::new();

    assert!(__private::run_selected_init_callback(
        &mut transaction,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        dreamvm_bif_traits::NifLoadTermDocument::scalar(
            dreamvm_bif_traits::NifLoadTermNodeKind::Nil
        ),
        |env, _load_info| {
            let self_pid = env.pid();
            assert_eq!(self_pid.0, caller);
            assert!(self_pid.clone().is_alive(env));
            assert_eq!(self_pid.encode(env).decode::<LocalPid>().unwrap(), self_pid);

            let created = Atom::from_str(env, "init_atom_ÿ").unwrap();
            assert_eq!(created.as_str(), "init_atom_ÿ");
            assert_eq!(
                Atom::try_from_bytes(env, b"init_atom_\xff")
                    .unwrap()
                    .unwrap(),
                created
            );
            assert_eq!(
                created.clone().encode(env).decode::<Atom>().unwrap(),
                created
            );

            let named_pid = env
                .whereis_pid(Atom::from_name("init_receiver").unwrap())
                .unwrap();
            assert_eq!(named_pid.0, named);
            assert!(env.is_process_alive(named_pid.clone()));
            assert_eq!(env.whereis_pid(named_pid.clone()).unwrap(), named_pid);
            assert!(
                env.whereis_pid(Atom::from_name("init_missing").unwrap())
                    .is_none()
            );
            assert!(env.whereis_pid(42_i64).is_none());

            let foreign = LocalPid::bound(caller.clone(), foreign_domain);
            assert!(!env.is_process_alive(foreign));

            let error = env.error_tuple("reason");
            let fields = crate::types::tuple::get_tuple(error).expect("error tuple");
            assert_eq!(fields[0].decode::<Atom>().unwrap().as_str(), "error");
            assert_eq!(fields[1].decode::<Binary>().unwrap().as_slice(), b"reason");
            true
        },
    ));
}

#[cfg(feature = "serde")]
#[test]
fn process_bound_init_env_supports_atom_bearing_serde() {
    let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = TestExternalTermDecoder::default();
    let mut process = TestInitProcess::new(&mut external_term);
    assert!(__private::run_selected_init_callback(
        &mut transaction,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        dreamvm_bif_traits::NifLoadTermDocument::scalar(
            dreamvm_bif_traits::NifLoadTermNodeKind::Nil
        ),
        |env, _load_info| {
            let term = crate::serde::to_term(env, Some(17_u64)).unwrap();
            assert_eq!(
                crate::serde::from_term::<Option<u64>>(term).unwrap(),
                Some(17)
            );
            true
        },
    ));
}

#[test]
fn init_send_uses_exact_process_authority_and_rejects_foreign_pids_before_encoding() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ObservedEncoder(Arc<AtomicBool>);

    impl Encoder for ObservedEncoder {
        fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
            self.0.store(true, Ordering::SeqCst);
            1_i64.encode(env)
        }
    }

    let foreign_identity = dreamvm_term::VmIdentityDomain::new();
    let foreign_pid = LocalPid::bound(
        foreign_identity.mint_pid(1, 0).expect("foreign test pid"),
        dreamvm_bif_traits::LocalPidDomain::from_vm_domain(foreign_identity),
    );
    let dirty_encoded = Arc::new(AtomicBool::new(false));
    let dirty = with_unadmitted_call(|env, _args| {
        let _ = env.send(&foreign_pid, ObservedEncoder(Arc::clone(&dirty_encoded)));
        __private::NifReturned::BadArg
    })
    .expect_err("dirty process queries do not grant the send effect");
    assert_eq!(dirty, TestNifFailure::Panicked);
    assert!(
        !dirty_encoded.load(Ordering::SeqCst),
        "dirty send must reject before application encoding side effects"
    );

    let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = TestExternalTermDecoder::default();
    let mut process = TestInitProcess::new(&mut external_term);
    let target = process.add_named_process("init_send_target", 2);
    let foreign = LocalPid::bound(target.clone(), dreamvm_bif_traits::LocalPidDomain::new());
    let foreign_encoded = Arc::new(AtomicBool::new(false));
    assert!(__private::run_selected_init_callback(
        &mut transaction,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        dreamvm_bif_traits::NifLoadTermDocument::scalar(
            dreamvm_bif_traits::NifLoadTermNodeKind::Nil
        ),
        |env, _load_info| {
            let target = env
                .whereis_pid(Atom::from_name("init_send_target").unwrap())
                .unwrap();
            assert!(env.send(&target, ("init", 1_i64)).is_ok());
            assert!(
                env.send(&foreign, ObservedEncoder(Arc::clone(&foreign_encoded)))
                    .is_err()
            );
            true
        },
    ));
    assert!(!foreign_encoded.load(Ordering::SeqCst));
    assert_eq!(process.sent.len(), 1);
    assert_eq!(process.sent[0].0, target);
    let sent = process.sent[0].1.clone();
    assert_eq!(sent.tuple_arity(), Some(2));
    assert_eq!(
        sent.tuple_field(0).unwrap().binary_bytes(),
        Some(b"init".as_slice())
    );
    assert_eq!(sent.tuple_field(1).unwrap().integer_value(), Some(1.into()));
}

#[test]
fn init_send_side_effect_survives_callback_veto_and_panic() {
    let mut timeslice = TestInitTimeslice::default();
    let mut external_term = TestExternalTermDecoder::default();
    let mut process = TestInitProcess::new(&mut external_term);
    let caller = process.caller.clone();

    let mut vetoed = dreamvm_resources::NativeResourceTransaction::new("mod", "vetoed");
    assert!(!__private::run_selected_init_callback(
        &mut vetoed,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        dreamvm_bif_traits::NifLoadTermDocument::scalar(
            dreamvm_bif_traits::NifLoadTermNodeKind::Nil
        ),
        |env, _load_info| {
            let caller = env.pid();
            env.send(&caller, "before-veto").unwrap();
            false
        },
    ));

    let mut panicked = dreamvm_resources::NativeResourceTransaction::new("mod", "panicked");
    assert!(!__private::run_selected_init_callback(
        &mut panicked,
        &init_resource_domain(),
        &mut timeslice,
        &mut process,
        dreamvm_bif_traits::NifLoadTermDocument::scalar(
            dreamvm_bif_traits::NifLoadTermNodeKind::Nil
        ),
        |env, _load_info| {
            let caller = env.pid();
            env.send(&caller, "before-panic").unwrap();
            panic!("veto after send")
        },
    ));

    assert_eq!(
        process.sent,
        vec![
            (
                caller.clone(),
                Arc::new(SelectedCallTerm::Binary(Arc::from(b"before-veto".to_vec())))
            ),
            (
                caller,
                Arc::new(SelectedCallTerm::Binary(Arc::from(
                    b"before-panic".to_vec()
                )))
            ),
        ]
    );
}
