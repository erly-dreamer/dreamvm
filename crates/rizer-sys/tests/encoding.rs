//! Unit tests for `sys` BIF RPC envelope encoding.
//!
//! Verifies that each encoder produces the correct `(module, function, args)`
//! `RpcEnvelope`. Args lists are pattern-matched to confirm element shape.
//!
//! Per ADR 0017's test-allocation discipline, these tests are pure-function
//! sans-io; no `Adapter`, no `SysClient`. Lifecycle and real-OTP integration
//! tests live in `rizer-sys-blocking`.

use std::num::NonZeroU32;

use rizer_etf::Term;
use rizer_otp_harness::mock::{atom, atom_term};
use rizer_symbols::{Atom, Pid};
use rizer_sys::{
    LogFlag, RpcEnvelope, StatisticsFlag, encode_get_state_call, encode_get_status_call,
    encode_log_call, encode_resume_call, encode_statistics_call, encode_suspend_call, name_local,
    name_pid,
};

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
                    // u32::MAX little-endian = [0xFF, 0xFF, 0xFF, 0xFF].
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
