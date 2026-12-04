use dreamvm_test_support::otp_harness::mock::{atom, atom_term};
use erly_etf::Term;
use erly_inspect::supervisor::{
    AutoShutdown, ChildSpec, ChildSpecType, ChildStart, Modules, Restart, RpcEnvelope, Shutdown,
    SupervisorTimeout, encode_check_childspecs_call,
    encode_check_childspecs_with_auto_shutdown_call, encode_count_children_call,
    encode_delete_child_call, encode_get_callback_module_call, encode_get_childspec_call,
    encode_restart_child_call, encode_start_child_call_typed, encode_stop_call,
    encode_stop_with_reason_call, encode_terminate_child_call, encode_which_child_call,
    encode_which_children_call, sup_local, sup_pid,
};
use erly_symbols::{Atom, Pid};

fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, .. } => elements.as_slice(),
        Term::Nil => &[],
        _ => panic!("expected list, got {t:?}"),
    }
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

// ---------------------------------------------------------------------------
// which_children
// ---------------------------------------------------------------------------

#[test]
fn which_children_module_and_function() {
    let env = encode_which_children_call(atom_term("my_sup"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "which_children");
}

#[test]
fn which_children_args_has_one_element() {
    let env = encode_which_children_call(atom_term("my_sup"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "which_children takes 1 arg (sup_ref)");
}

#[test]
fn which_children_passes_sup_ref_through() {
    let sup_ref = atom_term("my_supervisor");
    let env = encode_which_children_call(sup_ref.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], sup_ref);
}

#[test]
fn which_children_label() {
    let env = encode_which_children_call(atom_term("s"));
    assert_eq!(env.label, "supervisor:which_children");
}

#[test]
fn which_child_encodes_two_arguments() {
    let sup_ref = atom_term("my_sup");
    let id = Term::Integer(42);
    let env = encode_which_child_call(sup_ref.clone(), id.clone());
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "which_child");
    assert_eq!(env.label, "supervisor:which_child");
    assert_eq!(extract_list_elements(&env.args), &[sup_ref, id]);
}

#[test]
fn check_childspecs_encodes_both_arities_and_options() {
    let specs = Term::Nil;
    let one = encode_check_childspecs_call(specs.clone());
    assert_eq!(one.function.as_str(), "check_childspecs");
    assert_eq!(
        extract_list_elements(&one.args),
        std::slice::from_ref(&specs)
    );

    for (option, atom_name) in [
        (AutoShutdown::Undefined, "undefined"),
        (AutoShutdown::Never, "never"),
        (AutoShutdown::AnySignificant, "any_significant"),
        (AutoShutdown::AllSignificant, "all_significant"),
    ] {
        let two = encode_check_childspecs_with_auto_shutdown_call(specs.clone(), option);
        assert_eq!(
            extract_list_elements(&two.args),
            &[specs.clone(), atom_term(atom_name)]
        );
    }
}

// ---------------------------------------------------------------------------
// count_children
// ---------------------------------------------------------------------------

#[test]
fn count_children_module_and_function() {
    let env = encode_count_children_call(atom_term("my_sup"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "count_children");
}

#[test]
fn count_children_args_has_one_element() {
    let env = encode_count_children_call(atom_term("my_sup"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
}

#[test]
fn count_children_label() {
    let env = encode_count_children_call(atom_term("s"));
    assert_eq!(env.label, "supervisor:count_children");
}

// ---------------------------------------------------------------------------
// get_childspec
// ---------------------------------------------------------------------------

#[test]
fn get_childspec_module_and_function() {
    let env = encode_get_childspec_call(atom_term("my_sup"), atom_term("child1"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "get_childspec");
}

#[test]
fn get_childspec_args_has_two_elements() {
    let env = encode_get_childspec_call(atom_term("my_sup"), atom_term("child1"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "get_childspec takes 2 args (sup_ref, id)");
}

#[test]
fn get_childspec_passes_sup_ref_and_id_through() {
    let sup = atom_term("my_sup");
    let id = atom_term("worker1");
    let env = encode_get_childspec_call(sup.clone(), id.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], sup);
    assert_eq!(elems[1], id);
}

#[test]
fn get_childspec_with_integer_id() {
    let id = Term::SmallInteger(42);
    let env = encode_get_childspec_call(atom_term("my_sup"), id.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[1], id);
}

#[test]
fn get_childspec_label() {
    let env = encode_get_childspec_call(atom_term("s"), atom_term("c"));
    assert_eq!(env.label, "supervisor:get_childspec");
}

// ---------------------------------------------------------------------------
// sup_local / sup_pid helpers
// ---------------------------------------------------------------------------

#[test]
fn sup_local_produces_atom_term() {
    let name = erly_symbols::Atom::from_utf8(b"my_sup").unwrap();
    let term = sup_local(name.clone());
    assert_eq!(term, Term::Atom(name));
}

#[test]
fn sup_pid_produces_pid_term() {
    let pid = make_pid();
    let term = sup_pid(pid.clone());
    assert_eq!(term, Term::Pid(pid));
}

#[test]
fn which_children_with_sup_pid() {
    let pid = make_pid();
    let sup_ref = sup_pid(pid.clone());
    let env = encode_which_children_call(sup_ref.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], sup_ref);
}

// ---------------------------------------------------------------------------
// Distinct encoders: module/function combinations differ
// ---------------------------------------------------------------------------

#[test]
fn three_encoders_produce_distinct_function_names() {
    let s = atom_term("sup");
    let e1 = encode_which_children_call(s.clone());
    let e2 = encode_count_children_call(s.clone());
    let e3 = encode_get_childspec_call(s.clone(), atom_term("id"));
    assert_eq!(e1.module.as_str(), "supervisor");
    assert_eq!(e2.module.as_str(), "supervisor");
    assert_eq!(e3.module.as_str(), "supervisor");
    assert_ne!(e1.function.as_str(), e2.function.as_str());
    assert_ne!(e1.function.as_str(), e3.function.as_str());
    assert_ne!(e2.function.as_str(), e3.function.as_str());
}

// ---------------------------------------------------------------------------
// RpcEnvelope is Clone
// ---------------------------------------------------------------------------

#[test]
fn rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_which_children_call(atom_term("sup"));
    let _clone = env.clone();
}

#[test]
fn count_children_envelope_is_clone() {
    let env: RpcEnvelope = encode_count_children_call(atom_term("sup"));
    let _clone = env.clone();
}

#[test]
fn get_childspec_envelope_is_clone() {
    let env: RpcEnvelope = encode_get_childspec_call(atom_term("sup"), atom_term("child"));
    let _clone = env.clone();
}

// ---------------------------------------------------------------------------
// restart_child / terminate_child / delete_child (destructive verbs)
// ---------------------------------------------------------------------------

#[test]
fn restart_child_module_and_function() {
    let env = encode_restart_child_call(atom_term("sup"), atom_term("child"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "restart_child");
    assert_eq!(env.label, "supervisor:restart_child");
    assert_eq!(extract_list_elements(&env.args).len(), 2);
}

#[test]
fn terminate_child_module_and_function() {
    let env = encode_terminate_child_call(atom_term("sup"), atom_term("child"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "terminate_child");
    assert_eq!(env.label, "supervisor:terminate_child");
    assert_eq!(extract_list_elements(&env.args).len(), 2);
}

#[test]
fn delete_child_module_and_function() {
    let env = encode_delete_child_call(atom_term("sup"), atom_term("child"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "delete_child");
    assert_eq!(env.label, "supervisor:delete_child");
    assert_eq!(extract_list_elements(&env.args).len(), 2);
}

// ---------------------------------------------------------------------------
// stop
// ---------------------------------------------------------------------------

#[test]
fn stop_default_encodes_one_argument() {
    let sup_ref = atom_term("sup");
    let env = encode_stop_call(sup_ref.clone());
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "stop");
    assert_eq!(env.label, "supervisor:stop");
    assert_eq!(extract_list_elements(&env.args), &[sup_ref]);
}

#[test]
fn stop_with_reason_preserves_open_reason_and_encodes_timeout_options() {
    let reason = Term::Tuple(vec![atom_term("shutdown"), Term::Integer(7)]);
    for (timeout, expected) in [
        (SupervisorTimeout::Millis(0), Term::Integer(0)),
        (SupervisorTimeout::Millis(250), Term::Integer(250)),
        (
            SupervisorTimeout::Millis(i32::MAX as u64),
            Term::Integer(i32::MAX),
        ),
        (SupervisorTimeout::Infinity, atom_term("infinity")),
    ] {
        let env = encode_stop_with_reason_call(atom_term("sup"), reason.clone(), timeout);
        assert_eq!(env.module.as_str(), "supervisor");
        assert_eq!(env.function.as_str(), "stop");
        assert_eq!(env.label, "supervisor:stop");
        assert_eq!(
            extract_list_elements(&env.args),
            &[atom_term("sup"), reason.clone(), expected]
        );
    }
}

#[test]
fn stop_timeout_encodes_large_milliseconds_as_canonical_positive_bigints() {
    for value in [i32::MAX as u64 + 1, u64::MAX] {
        let env = encode_stop_with_reason_call(
            atom_term("sup"),
            atom_term("shutdown"),
            SupervisorTimeout::Millis(value),
        );
        let timeout = &extract_list_elements(&env.args)[2];
        let Term::BigInt(bigint) = timeout else {
            panic!("expected BigInt for {value}, got {timeout:?}");
        };
        let mut expected_digits = value.to_le_bytes().to_vec();
        while expected_digits.last() == Some(&0) {
            expected_digits.pop();
        }
        assert_eq!(bigint.sign, erly_etf::Sign::Positive);
        assert_eq!(bigint.digits, expected_digits);
        assert_ne!(bigint.digits.last(), Some(&0));
    }
}

// ---------------------------------------------------------------------------
// get_callback_module (takes a pid(), not a sup_ref())
// ---------------------------------------------------------------------------

#[test]
fn get_callback_module_module_and_function() {
    let env = encode_get_callback_module_call(make_pid());
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "get_callback_module");
    assert_eq!(env.label, "supervisor:get_callback_module");
}

#[test]
fn get_callback_module_arg_is_the_pid() {
    let pid = make_pid();
    let env = encode_get_callback_module_call(pid.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "get_callback_module takes 1 arg (pid)");
    assert_eq!(
        elems[0],
        Term::Pid(pid),
        "the sole arg is the supervisor pid"
    );
}

// ---------------------------------------------------------------------------
// ChildSpec builder
// ---------------------------------------------------------------------------

fn make_start(module: &str, function: &str) -> ChildStart {
    ChildStart::new(
        Atom::from_utf8(module.as_bytes()).unwrap(),
        Atom::from_utf8(function.as_bytes()).unwrap(),
        Vec::new(),
    )
}

fn extract_map_pairs(t: &Term) -> &[(Term, Term)] {
    match t {
        Term::Map(pairs) => pairs.as_slice(),
        _ => panic!("expected Term::Map, got {t:?}"),
    }
}

fn find_map_value<'a>(pairs: &'a [(Term, Term)], key: &str) -> Option<&'a Term> {
    pairs
        .iter()
        .find(|(k, _)| matches!(k, Term::Atom(a) if a.as_str() == key))
        .map(|(_, v)| v)
}

/// Minimum spec: only id + start; all optional fields omitted.
/// OTP fills defaults in do_check_childspec/2 for absent optional keys.
#[test]
fn child_spec_minimum_encodes_id_and_start_only() {
    let id = atom_term("worker1");
    let start = make_start("my_module", "start_link");
    let spec = ChildSpec::new(id.clone(), start);
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);

    assert_eq!(
        pairs.len(),
        2,
        "minimum spec should have 2 keys: id + start"
    );
    assert_eq!(
        find_map_value(pairs, "id"),
        Some(&id),
        "id key should round-trip"
    );
    // start => {my_module, start_link, []}
    let start = find_map_value(pairs, "start").expect("start key must be present");
    match start {
        Term::Tuple(elems) => {
            assert_eq!(elems.len(), 3, "start MFA tuple must have 3 elements");
            assert_eq!(elems[0], atom_term("my_module"), "module atom");
            assert_eq!(elems[1], atom_term("start_link"), "function atom");
            assert_eq!(elems[2], Term::Nil, "args list is empty");
        }
        other => panic!("start value should be a Tuple, got {other:?}"),
    }
}

#[test]
fn child_spec_start_preserves_nonempty_arguments() {
    let start = ChildStart::new(
        Atom::known("my_module"),
        Atom::known("start_link"),
        vec![Term::Atom(Atom::known("configured"))],
    );
    let encoded = ChildSpec::new(atom_term("worker1"), start).encode();
    let pairs = extract_map_pairs(&encoded);
    let start = find_map_value(pairs, "start").expect("start key");

    assert_eq!(
        start,
        &Term::Tuple(vec![
            atom_term("my_module"),
            atom_term("start_link"),
            Term::List {
                elements: vec![atom_term("configured")],
                tail: Box::new(Term::Nil),
            },
        ])
    );
}

/// Full spec: all six fields set.
#[test]
fn child_spec_full_encodes_all_six_fields() {
    let id = atom_term("full_worker");
    let start = make_start("full_mod", "start_link");
    let spec = ChildSpec::new(id.clone(), start)
        .with_restart(Restart::Transient)
        .with_shutdown(Shutdown::Millis(3000))
        .with_child_type(ChildSpecType::Worker)
        .with_modules(Modules::List(vec![Atom::from_utf8(b"full_mod").unwrap()]));
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);

    assert_eq!(pairs.len(), 6, "full spec should have 6 keys");
    assert_eq!(find_map_value(pairs, "id"), Some(&id));
    assert!(find_map_value(pairs, "start").is_some());
    assert_eq!(
        find_map_value(pairs, "restart"),
        Some(&atom_term("transient"))
    );
    assert_eq!(
        find_map_value(pairs, "shutdown"),
        Some(&Term::Integer(3000))
    );
    assert_eq!(find_map_value(pairs, "type"), Some(&atom_term("worker")));
    let modules = find_map_value(pairs, "modules").expect("modules key");
    assert!(
        matches!(modules, Term::List { .. }),
        "modules should be a list; got {modules:?}"
    );
}

/// `significant` encodes as the atom `true` / `false` and is omitted when
/// unset (OTP applies `false` in `do_check_childspec/2`).
#[test]
fn child_spec_significant_encodes_boolean_atom() {
    let spec = ChildSpec::new(atom_term("sig_worker"), make_start("m", "f"))
        .with_restart(Restart::Temporary)
        .with_significant(true);
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert_eq!(
        find_map_value(pairs, "significant"),
        Some(&atom_term("true")),
        "significant => true must encode as the atom `true`"
    );

    let spec =
        ChildSpec::new(atom_term("plain_worker"), make_start("m", "f")).with_significant(false);
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert_eq!(
        find_map_value(pairs, "significant"),
        Some(&atom_term("false")),
        "significant => false must encode as the atom `false`"
    );

    let spec = ChildSpec::new(atom_term("unset_worker"), make_start("m", "f"));
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert!(
        find_map_value(pairs, "significant").is_none(),
        "unset significant must be omitted so OTP applies its default"
    );
}

/// Restart::Permanent encodes as the atom `permanent`.
#[test]
fn child_spec_restart_permanent() {
    let spec =
        ChildSpec::new(atom_term("w"), make_start("m", "f")).with_restart(Restart::Permanent);
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert_eq!(
        find_map_value(pairs, "restart"),
        Some(&atom_term("permanent"))
    );
}

/// Restart::Transient encodes as the atom `transient`.
#[test]
fn child_spec_restart_transient() {
    let spec =
        ChildSpec::new(atom_term("w"), make_start("m", "f")).with_restart(Restart::Transient);
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert_eq!(
        find_map_value(pairs, "restart"),
        Some(&atom_term("transient"))
    );
}

/// Restart::Temporary encodes as the atom `temporary`.
#[test]
fn child_spec_restart_temporary() {
    let spec =
        ChildSpec::new(atom_term("w"), make_start("m", "f")).with_restart(Restart::Temporary);
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert_eq!(
        find_map_value(pairs, "restart"),
        Some(&atom_term("temporary"))
    );
}

/// Shutdown::Brutal encodes as the atom `brutal_kill`.
#[test]
fn child_spec_shutdown_brutal_kill() {
    let spec = ChildSpec::new(atom_term("w"), make_start("m", "f")).with_shutdown(Shutdown::Brutal);
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert_eq!(
        find_map_value(pairs, "shutdown"),
        Some(&atom_term("brutal_kill"))
    );
}

/// Shutdown::Millis(5000) encodes as an integer.
#[test]
fn child_spec_shutdown_millis() {
    let spec =
        ChildSpec::new(atom_term("w"), make_start("m", "f")).with_shutdown(Shutdown::Millis(5000));
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert_eq!(
        find_map_value(pairs, "shutdown"),
        Some(&Term::Integer(5000))
    );
}

/// `Shutdown::Millis(n)` above `i32::MAX` encodes as a `BigInt`, not a
/// silently-truncated negative `Integer`. OTP accepts any `non_neg_integer()`
/// for shutdown timeouts; the i32-wraparound shape would be rejected by
/// `validShutdown/1` (lib/stdlib/src/supervisor.erl).
#[test]
fn child_spec_shutdown_millis_above_i32_max_encodes_bigint() {
    let value = (i32::MAX as u64) + 1;
    let spec =
        ChildSpec::new(atom_term("w"), make_start("m", "f")).with_shutdown(Shutdown::Millis(value));
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    let shutdown = find_map_value(pairs, "shutdown").expect("shutdown key present");
    match shutdown {
        Term::BigInt(bi) => {
            assert_eq!(bi.sign, erly_etf::Sign::Positive);
            // Reconstruct the magnitude from little-endian digits and
            // verify it matches the input value.
            let mut reconstructed: u64 = 0;
            for (i, byte) in bi.digits.iter().enumerate() {
                reconstructed |= (*byte as u64) << (i * 8);
            }
            assert_eq!(reconstructed, value);
        }
        other => panic!("expected BigInt for over-i32 shutdown timeout, got {other:?}"),
    }
}

/// `Shutdown::Millis(n)` above `u32::MAX` stays representable in the
/// typed builder and encodes as the same non-negative ETF bigint OTP
/// accepts for `timeout()`.
#[test]
fn child_spec_shutdown_millis_above_u32_max_encodes_bigint() {
    let value = (u32::MAX as u64) + 1;
    let spec =
        ChildSpec::new(atom_term("w"), make_start("m", "f")).with_shutdown(Shutdown::Millis(value));
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    let shutdown = find_map_value(pairs, "shutdown").expect("shutdown key present");
    match shutdown {
        Term::BigInt(bi) => {
            assert_eq!(bi.sign, erly_etf::Sign::Positive);
            let mut reconstructed: u64 = 0;
            for (i, byte) in bi.digits.iter().enumerate() {
                reconstructed |= (*byte as u64) << (i * 8);
            }
            assert_eq!(reconstructed, value);
        }
        other => panic!("expected BigInt for over-u32 shutdown timeout, got {other:?}"),
    }
}

/// Shutdown::Infinity encodes as the atom `infinity`.
#[test]
fn child_spec_shutdown_infinity() {
    let spec =
        ChildSpec::new(atom_term("w"), make_start("m", "f")).with_shutdown(Shutdown::Infinity);
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert_eq!(
        find_map_value(pairs, "shutdown"),
        Some(&atom_term("infinity"))
    );
}

/// ChildSpecType::Worker encodes as the atom `worker`.
#[test]
fn child_spec_type_worker() {
    let spec =
        ChildSpec::new(atom_term("w"), make_start("m", "f")).with_child_type(ChildSpecType::Worker);
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert_eq!(find_map_value(pairs, "type"), Some(&atom_term("worker")));
}

/// ChildSpecType::Supervisor encodes as the atom `supervisor`.
#[test]
fn child_spec_type_supervisor() {
    let spec = ChildSpec::new(atom_term("w"), make_start("m", "f"))
        .with_child_type(ChildSpecType::Supervisor);
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert_eq!(
        find_map_value(pairs, "type"),
        Some(&atom_term("supervisor"))
    );
}

/// Modules::Dynamic encodes as the atom `dynamic`.
#[test]
fn child_spec_modules_dynamic() {
    let spec = ChildSpec::new(atom_term("w"), make_start("m", "f")).with_modules(Modules::Dynamic);
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    assert_eq!(
        find_map_value(pairs, "modules"),
        Some(&atom_term("dynamic"))
    );
}

/// Modules::List([my_mod]) encodes as a proper list of atoms.
#[test]
fn child_spec_modules_list() {
    let mod_atom = Atom::from_utf8(b"my_mod").unwrap();
    let spec = ChildSpec::new(atom_term("w"), make_start("m", "f"))
        .with_modules(Modules::List(vec![mod_atom.clone()]));
    let encoded = spec.encode();
    let pairs = extract_map_pairs(&encoded);
    let modules = find_map_value(pairs, "modules").expect("modules key");
    assert_eq!(
        modules,
        &Term::List {
            elements: vec![Term::Atom(mod_atom)],
            tail: Box::new(Term::Nil),
        }
    );
}

/// encode_start_child_call_typed threads through to a correctly-shaped envelope.
#[test]
fn encode_start_child_call_typed_produces_correct_envelope() {
    let sup_ref = atom_term("my_sup");
    let id = atom_term("typed_worker");
    let start = make_start("typed_mod", "start_link");
    let spec = ChildSpec::new(id.clone(), start)
        .with_restart(Restart::Permanent)
        .with_shutdown(Shutdown::Millis(5000));
    let env = encode_start_child_call_typed(sup_ref.clone(), &spec);

    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "start_child");
    assert_eq!(env.label, "supervisor:start_child");

    let args = extract_list_elements(&env.args);
    assert_eq!(args.len(), 2, "start_child takes 2 args");
    assert_eq!(args[0], sup_ref, "first arg is sup_ref");

    // Second arg is the encoded map.
    let pairs = extract_map_pairs(&args[1]);
    assert_eq!(find_map_value(pairs, "id"), Some(&id), "id in map matches");
}
