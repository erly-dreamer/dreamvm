use std::num::NonZeroU32;

use dreamvm_test_support::otp_harness::mock::{atom, atom_term, proper_list};
use erly_etf::Term;
use erly_inspect::sys::{
    LogFlag, RpcEnvelope, StatisticsFlag, SysTimeout, TraceFlag, encode_change_code_call,
    encode_get_log_call, encode_get_state_call, encode_get_status_call, encode_log_call,
    encode_no_debug_call, encode_remove_call, encode_resume_call, encode_statistics_call,
    encode_suspend_call, encode_terminate_call, encode_trace_call, encode_trace_with_timeout_call,
    name_local, name_pid,
};
use erly_symbols::{Atom, Pid};

/// Expose the argument elements of a proper list. An improper tail must
/// fail the helper (and therefore the test) rather than present the head
/// elements as a well-formed argument list.
fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.as_slice(),
        Term::Nil => &[],
        _ => panic!("expected proper list, got {t:?}"),
    }
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

// ---------------------------------------------------------------------------
// get_status
// ---------------------------------------------------------------------------

#[test]
fn get_status_module_and_function() {
    let env = encode_get_status_call(atom_term("code_server"));
    assert_eq!(env.module.as_str(), "sys");
    assert_eq!(env.function.as_str(), "get_status");
}

#[test]
fn get_status_args_has_one_element() {
    let env = encode_get_status_call(atom_term("code_server"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "get_status takes 1 arg (name)");
}

#[test]
fn get_status_passes_name_through() {
    let name = atom_term("my_server");
    let env = encode_get_status_call(name.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], name);
}

#[test]
fn get_status_label() {
    let env = encode_get_status_call(atom_term("s"));
    assert_eq!(env.label, "sys:get_status");
}

// ---------------------------------------------------------------------------
// get_state
// ---------------------------------------------------------------------------

#[test]
fn get_state_module_and_function() {
    let env = encode_get_state_call(atom_term("code_server"));
    assert_eq!(env.module.as_str(), "sys");
    assert_eq!(env.function.as_str(), "get_state");
}

#[test]
fn get_state_args_has_one_element() {
    let env = encode_get_state_call(atom_term("code_server"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
}

#[test]
fn get_state_passes_name_through() {
    let name = atom_term("my_server");
    let env = encode_get_state_call(name.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], name);
}

#[test]
fn get_state_label() {
    let env = encode_get_state_call(atom_term("s"));
    assert_eq!(env.label, "sys:get_state");
}

// ---------------------------------------------------------------------------
// log
// ---------------------------------------------------------------------------

#[test]
fn log_module_and_function() {
    let env = encode_log_call(atom_term("s"), LogFlag::Get);
    assert_eq!(env.module.as_str(), "sys");
    assert_eq!(env.function.as_str(), "log");
}

#[test]
fn log_args_has_two_elements() {
    let env = encode_log_call(atom_term("s"), LogFlag::Get);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "log takes 2 args (name, flag)");
}

#[test]
fn log_passes_name_through() {
    let name = atom_term("my_server");
    let env = encode_log_call(name.clone(), LogFlag::Off);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], name);
}

#[test]
fn log_flag_on_encodes_true() {
    let env = encode_log_call(atom_term("s"), LogFlag::On);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[1], atom_term("true"), "LogFlag::On should be 'true'");
}

#[test]
fn log_flag_on_last_encodes_tuple() {
    let env = encode_log_call(
        atom_term("s"),
        LogFlag::OnLast(NonZeroU32::new(20).unwrap()),
    );
    let elems = extract_list_elements(&env.args);
    match &elems[1] {
        Term::Tuple(fields) => {
            assert_eq!(fields.len(), 2);
            assert_eq!(fields[0], atom_term("true"));
            assert_eq!(fields[1], Term::Integer(20));
        }
        other => panic!("expected {{true, 20}} tuple, got {other:?}"),
    }
}

#[test]
fn log_flag_on_last_above_i32_max_encodes_bigint_not_panic() {
    // NonZeroU32 admits the full u32 range, including values exceeding
    // i32::MAX. The encoder must surface those as BigInt rather than
    // panicking, since OTP's pos_integer() is unbounded.
    let n = u32::MAX;
    let env = encode_log_call(atom_term("s"), LogFlag::OnLast(NonZeroU32::new(n).unwrap()));
    let elems = extract_list_elements(&env.args);
    match &elems[1] {
        Term::Tuple(fields) => {
            assert_eq!(fields.len(), 2);
            assert_eq!(fields[0], atom_term("true"));
            match &fields[1] {
                Term::BigInt(b) => {
                    // u32::MAX positive little-endian =
                    // [0xFF, 0xFF, 0xFF, 0xFF]; the sign must be compared
                    // too -- the same digits with the negative sign would
                    // denote -4294967295, not the supplied positive value.
                    assert_eq!(b.sign, erly_etf::Sign::Positive);
                    assert_eq!(b.digits, vec![0xFF, 0xFF, 0xFF, 0xFF]);
                }
                other => panic!("expected BigInt for u32::MAX, got {other:?}"),
            }
        }
        other => panic!("expected tuple, got {other:?}"),
    }
}

#[test]
fn log_flag_off_encodes_false() {
    let env = encode_log_call(atom_term("s"), LogFlag::Off);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[1], atom_term("false"));
}

#[test]
fn log_flag_get_encodes_get() {
    let env = encode_log_call(atom_term("s"), LogFlag::Get);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[1], atom_term("get"));
}

#[test]
fn log_flag_print_encodes_print() {
    let env = encode_log_call(atom_term("s"), LogFlag::Print);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[1], atom_term("print"));
}

#[test]
fn log_label() {
    let env = encode_log_call(atom_term("s"), LogFlag::Get);
    assert_eq!(env.label, "sys:log");
}

#[test]
fn trace_encodes_both_flags_and_arities() {
    for (flag, expected) in [
        (TraceFlag::On, atom_term("true")),
        (TraceFlag::Off, atom_term("false")),
    ] {
        let two = encode_trace_call(atom_term("s"), flag);
        assert_eq!(two.function.as_str(), "trace");
        assert_eq!(
            extract_list_elements(&two.args),
            &[atom_term("s"), expected.clone()]
        );

        let three = encode_trace_with_timeout_call(atom_term("s"), flag, SysTimeout::Infinity);
        assert_eq!(
            extract_list_elements(&three.args),
            &[atom_term("s"), expected, atom_term("infinity")]
        );
    }
}

#[test]
fn trace_timeout_covers_zero_and_large_milliseconds() {
    let zero = encode_trace_with_timeout_call(atom_term("s"), TraceFlag::On, SysTimeout::Millis(0));
    assert_eq!(extract_list_elements(&zero.args)[2], Term::Integer(0));

    for value in [i32::MAX as u64, i32::MAX as u64 + 1, u64::MAX] {
        let env = encode_trace_with_timeout_call(
            atom_term("s"),
            TraceFlag::Off,
            SysTimeout::Millis(value),
        );
        let timeout = &extract_list_elements(&env.args)[2];
        if value == i32::MAX as u64 {
            assert_eq!(timeout, &Term::Integer(i32::MAX));
        } else {
            // Compare the full value: sign and little-endian digits (high
            // zero bytes trimmed). i32::MAX + 1 = 0x80000000; u64::MAX is
            // eight 0xFF bytes. The same positive carrier for both inputs
            // would satisfy a sign-only assertion.
            let Term::BigInt(bigint) = timeout else {
                panic!("expected BigInt for {value}, got {timeout:?}");
            };
            assert_eq!(bigint.sign, erly_etf::Sign::Positive);
            let mut expected = value.to_le_bytes().to_vec();
            while expected.last() == Some(&0) {
                expected.pop();
            }
            assert_eq!(bigint.digits, expected, "digits for {value}");
        }
    }
}

#[test]
fn timeout_variants_encode_every_supported_sys_operation() {
    let name = atom_term("server");
    let calls = vec![
        erly_inspect::sys::encode_get_status_with_timeout_call(name.clone(), SysTimeout::Infinity),
        erly_inspect::sys::encode_get_state_with_timeout_call(name.clone(), SysTimeout::Infinity),
        erly_inspect::sys::encode_log_with_timeout_call(
            name.clone(),
            LogFlag::Off,
            SysTimeout::Infinity,
        ),
        erly_inspect::sys::encode_statistics_with_timeout_call(
            name.clone(),
            StatisticsFlag::Off,
            SysTimeout::Infinity,
        ),
        erly_inspect::sys::encode_suspend_with_timeout_call(name.clone(), SysTimeout::Infinity),
        erly_inspect::sys::encode_resume_with_timeout_call(name.clone(), SysTimeout::Infinity),
        erly_inspect::sys::encode_terminate_with_timeout_call(
            name.clone(),
            atom_term("shutdown"),
            SysTimeout::Infinity,
        ),
        erly_inspect::sys::encode_no_debug_with_timeout_call(name.clone(), SysTimeout::Infinity),
        erly_inspect::sys::encode_change_code_with_timeout_call(
            name.clone(),
            Atom::known("callback"),
            atom_term("old"),
            atom_term("extra"),
            SysTimeout::Infinity,
        ),
        erly_inspect::sys::encode_remove_with_timeout_call(
            name,
            atom_term("debug_id"),
            SysTimeout::Infinity,
        ),
    ];
    let expected = [
        ("get_status", 2),
        ("get_state", 2),
        ("log", 3),
        ("statistics", 3),
        ("suspend", 2),
        ("resume", 2),
        ("terminate", 3),
        ("no_debug", 2),
        ("change_code", 5),
        ("remove", 3),
    ];
    for (call, (function, arity)) in calls.iter().zip(expected) {
        assert_eq!(call.module.as_str(), "sys");
        assert_eq!(call.function.as_str(), function);
        let args = extract_list_elements(&call.args);
        assert_eq!(args.len(), arity);
        assert_eq!(args.last(), Some(&atom_term("infinity")));
    }
}

#[test]
fn get_log_passes_debug_structure_as_sole_argument() {
    let debug = proper_list(vec![Term::Tuple(vec![
        atom_term("log"),
        atom_term("opaque"),
    ])]);
    let env = encode_get_log_call(debug.clone());
    assert_eq!(env.module.as_str(), "sys");
    assert_eq!(env.function.as_str(), "get_log");
    assert_eq!(env.label, "sys:get_log");
    assert_eq!(extract_list_elements(&env.args), &[debug]);
}

// ---------------------------------------------------------------------------
// statistics
// ---------------------------------------------------------------------------

#[test]
fn statistics_module_and_function() {
    let env = encode_statistics_call(atom_term("s"), StatisticsFlag::Get);
    assert_eq!(env.module.as_str(), "sys");
    assert_eq!(env.function.as_str(), "statistics");
}

#[test]
fn statistics_args_has_two_elements() {
    let env = encode_statistics_call(atom_term("s"), StatisticsFlag::Get);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "statistics takes 2 args (name, flag)");
}

#[test]
fn statistics_passes_name_through() {
    let name = atom_term("my_server");
    let env = encode_statistics_call(name.clone(), StatisticsFlag::Get);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], name);
}

#[test]
fn statistics_flag_on_encodes_true() {
    let env = encode_statistics_call(atom_term("s"), StatisticsFlag::On);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[1], atom_term("true"));
}

#[test]
fn statistics_flag_off_encodes_false() {
    let env = encode_statistics_call(atom_term("s"), StatisticsFlag::Off);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[1], atom_term("false"));
}

#[test]
fn statistics_flag_get_encodes_get() {
    let env = encode_statistics_call(atom_term("s"), StatisticsFlag::Get);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[1], atom_term("get"));
}

#[test]
fn statistics_label() {
    let env = encode_statistics_call(atom_term("s"), StatisticsFlag::Get);
    assert_eq!(env.label, "sys:statistics");
}

// ---------------------------------------------------------------------------
// name_local / name_pid helpers
// ---------------------------------------------------------------------------

#[test]
fn name_local_produces_atom_term() {
    let name = Atom::from_utf8(b"my_server").unwrap();
    let term = name_local(name.clone());
    assert_eq!(term, Term::Atom(name));
}

#[test]
fn name_pid_produces_pid_term() {
    let pid = make_pid();
    let term = name_pid(pid.clone());
    assert_eq!(term, Term::Pid(pid));
}

#[test]
fn get_status_with_name_pid() {
    let pid = make_pid();
    let name = name_pid(pid.clone());
    let env = encode_get_status_call(name.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], name);
}

// ---------------------------------------------------------------------------
// Distinct encoders produce distinct function names
// ---------------------------------------------------------------------------

#[test]
fn four_encoders_produce_distinct_function_names() {
    let s = atom_term("s");
    let e1 = encode_get_status_call(s.clone());
    let e2 = encode_get_state_call(s.clone());
    let e3 = encode_log_call(s.clone(), LogFlag::Get);
    let e4 = encode_statistics_call(s.clone(), StatisticsFlag::Get);
    // All use module "sys"
    for e in &[&e1, &e2, &e3, &e4] {
        assert_eq!(e.module.as_str(), "sys");
    }
    // All function names are distinct
    let fns = [
        e1.function.as_str(),
        e2.function.as_str(),
        e3.function.as_str(),
        e4.function.as_str(),
    ];
    for i in 0..fns.len() {
        for j in (i + 1)..fns.len() {
            assert_ne!(
                fns[i], fns[j],
                "functions[{i}] and functions[{j}] should differ"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// RpcEnvelope is Clone
// ---------------------------------------------------------------------------

#[test]
fn rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_get_status_call(atom_term("s"));
    let _clone = env.clone();
}

#[test]
fn log_envelope_is_clone() {
    let env: RpcEnvelope = encode_log_call(atom_term("s"), LogFlag::Get);
    let _clone = env.clone();
}

#[test]
fn statistics_envelope_is_clone() {
    let env: RpcEnvelope = encode_statistics_call(atom_term("s"), StatisticsFlag::Get);
    let _clone = env.clone();
}

// ---------------------------------------------------------------------------
// suspend / resume (destructive verbs)
// ---------------------------------------------------------------------------

#[test]
fn suspend_module_and_function() {
    let env = encode_suspend_call(atom_term("worker"));
    assert_eq!(env.module.as_str(), "sys");
    assert_eq!(env.function.as_str(), "suspend");
    assert_eq!(env.label, "sys:suspend");
}

#[test]
fn suspend_args_has_one_element() {
    let env = encode_suspend_call(atom_term("worker"));
    let elements = extract_list_elements(&env.args);
    assert_eq!(elements.len(), 1);
    assert_eq!(elements[0], atom_term("worker"));
}

#[test]
fn resume_module_and_function() {
    let env = encode_resume_call(atom_term("worker"));
    assert_eq!(env.module.as_str(), "sys");
    assert_eq!(env.function.as_str(), "resume");
    assert_eq!(env.label, "sys:resume");
}

#[test]
fn resume_args_has_one_element() {
    let env = encode_resume_call(atom_term("worker"));
    let elements = extract_list_elements(&env.args);
    assert_eq!(elements.len(), 1);
    assert_eq!(elements[0], atom_term("worker"));
}

// ---------------------------------------------------------------------------
// terminate (destructive verb)
// ---------------------------------------------------------------------------

#[test]
fn terminate_module_and_function() {
    let env = encode_terminate_call(atom_term("worker"), atom_term("shutdown"));
    assert_eq!(env.module.as_str(), "sys");
    assert_eq!(env.function.as_str(), "terminate");
    assert_eq!(env.label, "sys:terminate");
}

#[test]
fn terminate_args_has_two_elements() {
    let reason = Term::Tuple(vec![atom_term("custom"), Term::SmallInteger(1)]);
    let env = encode_terminate_call(atom_term("worker"), reason.clone());
    let elements = extract_list_elements(&env.args);
    assert_eq!(elements.len(), 2, "terminate takes 2 args (name, reason)");
    assert_eq!(elements[0], atom_term("worker"));
    assert_eq!(elements[1], reason);
}

// ---------------------------------------------------------------------------
// no_debug (destructive verb)
// ---------------------------------------------------------------------------

#[test]
fn no_debug_module_and_function() {
    let env = encode_no_debug_call(atom_term("worker"));
    assert_eq!(env.module.as_str(), "sys");
    assert_eq!(env.function.as_str(), "no_debug");
    assert_eq!(env.label, "sys:no_debug");
}

#[test]
fn no_debug_args_has_one_element() {
    let env = encode_no_debug_call(atom_term("worker"));
    let elements = extract_list_elements(&env.args);
    assert_eq!(elements.len(), 1);
    assert_eq!(elements[0], atom_term("worker"));
}

// ---------------------------------------------------------------------------
// change_code (destructive verb)
// ---------------------------------------------------------------------------

#[test]
fn change_code_module_and_function() {
    let env = encode_change_code_call(
        atom_term("worker"),
        Atom::known("my_worker"),
        atom_term("undefined"),
        atom_term("extra"),
    );
    assert_eq!(env.module.as_str(), "sys");
    assert_eq!(env.function.as_str(), "change_code");
    assert_eq!(env.label, "sys:change_code");
}

#[test]
fn change_code_args_has_four_elements_in_order() {
    let module = Atom::known("my_worker");
    let old_vsn = atom_term("undefined");
    let extra = Term::SmallInteger(7);
    let env = encode_change_code_call(
        atom_term("worker"),
        module.clone(),
        old_vsn.clone(),
        extra.clone(),
    );
    let elements = extract_list_elements(&env.args);
    assert_eq!(
        elements.len(),
        4,
        "change_code takes 4 args (name, module, old_vsn, extra)"
    );
    assert_eq!(elements[0], atom_term("worker"));
    assert_eq!(elements[1], Term::Atom(module));
    assert_eq!(elements[2], old_vsn);
    assert_eq!(elements[3], extra);
}

// ---------------------------------------------------------------------------
// remove (destructive verb)
// ---------------------------------------------------------------------------

#[test]
fn remove_module_and_function() {
    let env = encode_remove_call(atom_term("worker"), atom_term("my_func_id"));
    assert_eq!(env.module.as_str(), "sys");
    assert_eq!(env.function.as_str(), "remove");
    assert_eq!(env.label, "sys:remove");
}

#[test]
fn remove_args_has_two_elements() {
    let func_id = atom_term("my_func_id");
    let env = encode_remove_call(atom_term("worker"), func_id.clone());
    let elements = extract_list_elements(&env.args);
    assert_eq!(
        elements.len(),
        2,
        "remove takes 2 args (name, func_or_func_id)"
    );
    assert_eq!(elements[0], atom_term("worker"));
    assert_eq!(elements[1], func_id);
}
