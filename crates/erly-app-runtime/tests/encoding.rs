//! Unit tests for application BIF RPC envelope encoding.
//!
//! Verifies that each encoder produces the correct `(module, function, args)`
//! `RpcEnvelope`. The args list is decoded to confirm element shape.

use erly_app_runtime::{
    AppTimeout, ApplicationKey, PidOrModule, encode_get_all_env_call, encode_get_all_key_call,
    encode_get_application_call, encode_get_key_call, encode_loaded_applications_call,
    encode_which_applications_call, encode_which_applications_with_timeout_call,
};
use erly_etf::Term;
use erly_symbols::{Atom, Pid};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, .. } => elements.as_slice(),
        Term::Nil => &[],
        _ => panic!("expected list, got {t:?}"),
    }
}

fn make_pid() -> Pid {
    Pid::new(Atom::known("nonode@nohost"), 42, 0, 1)
}

// ---------------------------------------------------------------------------
// which_applications
// ---------------------------------------------------------------------------

#[test]
fn which_applications_module_and_function() {
    let env = encode_which_applications_call();
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "which_applications");
}

#[test]
fn which_applications_args_nil() {
    let env = encode_which_applications_call();
    assert!(
        matches!(env.args, Term::Nil),
        "which_applications takes no args, expected Nil"
    );
}

#[test]
fn which_applications_label() {
    let env = encode_which_applications_call();
    assert_eq!(env.label, "application:which_applications");
}

// ---------------------------------------------------------------------------
// which_applications/1 (timeout form)
// ---------------------------------------------------------------------------

#[test]
fn which_applications_with_timeout_millis_module_and_function() {
    let env = encode_which_applications_with_timeout_call(AppTimeout::Millis(1000));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "which_applications");
}

#[test]
fn which_applications_with_timeout_millis_args_contains_integer() {
    let env = encode_which_applications_with_timeout_call(AppTimeout::Millis(1000));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "expected one arg (the timeout)");
    assert!(
        matches!(&elems[0], Term::Integer(1000)),
        "expected Integer(1000) for Millis(1000), got {:?}",
        elems[0]
    );
}

#[test]
fn which_applications_with_timeout_millis_label() {
    let env = encode_which_applications_with_timeout_call(AppTimeout::Millis(1000));
    assert_eq!(env.label, "application:which_applications/1");
}

#[test]
fn which_applications_with_timeout_infinity_args_contains_atom() {
    let env = encode_which_applications_with_timeout_call(AppTimeout::Infinity);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "expected one arg (the timeout)");
    assert!(
        matches!(&elems[0], Term::Atom(a) if a.as_str() == "infinity"),
        "expected Atom(infinity) for Infinity, got {:?}",
        elems[0]
    );
}

#[test]
fn which_applications_with_timeout_infinity_label() {
    let env = encode_which_applications_with_timeout_call(AppTimeout::Infinity);
    assert_eq!(env.label, "application:which_applications/1");
}

// ---------------------------------------------------------------------------
// loaded_applications
// ---------------------------------------------------------------------------

#[test]
fn loaded_applications_module_and_function() {
    let env = encode_loaded_applications_call();
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "loaded_applications");
}

#[test]
fn loaded_applications_args_nil() {
    let env = encode_loaded_applications_call();
    assert!(
        matches!(env.args, Term::Nil),
        "loaded_applications takes no args, expected Nil"
    );
}

#[test]
fn loaded_applications_label() {
    let env = encode_loaded_applications_call();
    assert_eq!(env.label, "application:loaded_applications");
}

// ---------------------------------------------------------------------------
// get_all_env
// ---------------------------------------------------------------------------

#[test]
fn get_all_env_module_and_function() {
    let env = encode_get_all_env_call(Atom::known("kernel"));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "get_all_env");
}

#[test]
fn get_all_env_args_is_list_with_app_atom() {
    let env = encode_get_all_env_call(Atom::known("kernel"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
    assert_eq!(elems[0], atom_term("kernel"));
}

#[test]
fn get_all_env_label() {
    let env = encode_get_all_env_call(Atom::known("stdlib"));
    assert_eq!(env.label, "application:get_all_env");
}

// ---------------------------------------------------------------------------
// get_all_key
// ---------------------------------------------------------------------------

#[test]
fn get_all_key_module_and_function() {
    let env = encode_get_all_key_call(Atom::known("kernel"));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "get_all_key");
}

#[test]
fn get_all_key_args_is_list_with_app_atom() {
    let env = encode_get_all_key_call(Atom::known("sasl"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
    assert_eq!(elems[0], atom_term("sasl"));
}

// ---------------------------------------------------------------------------
// get_application -- pid form (regression)
// ---------------------------------------------------------------------------

#[test]
fn get_application_pid_module_and_function() {
    let pid = make_pid();
    let env = encode_get_application_call(PidOrModule::Pid(pid));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "get_application");
}

#[test]
fn get_application_pid_args_contains_pid() {
    let pid = make_pid();
    let env = encode_get_application_call(PidOrModule::Pid(pid.clone()));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
    assert!(
        matches!(&elems[0], Term::Pid(p) if *p == pid),
        "expected Pid in args, got {:?}",
        elems[0]
    );
}

// ---------------------------------------------------------------------------
// get_application -- module atom form
// ---------------------------------------------------------------------------

#[test]
fn get_application_module_atom_module_and_function() {
    let env = encode_get_application_call(PidOrModule::Module(Atom::known("gen_server")));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "get_application");
}

#[test]
fn get_application_module_atom_args_contains_atom() {
    let env = encode_get_application_call(PidOrModule::Module(Atom::known("gen_server")));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
    assert_eq!(
        elems[0],
        atom_term("gen_server"),
        "expected module atom in args, got {:?}",
        elems[0]
    );
}

#[test]
fn get_application_module_atom_label() {
    let env = encode_get_application_call(PidOrModule::Module(Atom::known("lists")));
    assert_eq!(env.label, "application:get_application");
}

// ---------------------------------------------------------------------------
// get_key -- one test per ApplicationKey variant
// ---------------------------------------------------------------------------

fn check_get_key(key: ApplicationKey, expected_wire_atom: &str) {
    let env = encode_get_key_call(Atom::known("kernel"), key);
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "get_key");
    let elems = extract_list_elements(&env.args);
    assert_eq!(
        elems.len(),
        2,
        "get_key args should have 2 elements (app, key)"
    );
    assert_eq!(
        elems[0],
        atom_term("kernel"),
        "first arg should be app atom"
    );
    assert_eq!(
        elems[1],
        atom_term(expected_wire_atom),
        "second arg should be key wire atom"
    );
}

#[test]
fn get_key_description() {
    check_get_key(ApplicationKey::Description, "description");
}

#[test]
fn get_key_vsn() {
    check_get_key(ApplicationKey::Vsn, "vsn");
}

#[test]
fn get_key_id() {
    check_get_key(ApplicationKey::Id, "id");
}

#[test]
fn get_key_modules() {
    check_get_key(ApplicationKey::Modules, "modules");
}

#[test]
fn get_key_max_p() {
    check_get_key(ApplicationKey::MaxP, "maxP");
}

#[test]
fn get_key_max_t() {
    check_get_key(ApplicationKey::MaxT, "maxT");
}

#[test]
fn get_key_registered() {
    check_get_key(ApplicationKey::Registered, "registered");
}

#[test]
fn get_key_included_applications() {
    check_get_key(
        ApplicationKey::IncludedApplications,
        "included_applications",
    );
}

#[test]
fn get_key_optional_applications() {
    check_get_key(
        ApplicationKey::OptionalApplications,
        "optional_applications",
    );
}

#[test]
fn get_key_applications() {
    check_get_key(ApplicationKey::Applications, "applications");
}

#[test]
fn get_key_env() {
    check_get_key(ApplicationKey::Env, "env");
}

#[test]
fn get_key_mod() {
    check_get_key(ApplicationKey::Mod, "mod");
}

#[test]
fn get_key_start_phases() {
    check_get_key(ApplicationKey::StartPhases, "start_phases");
}

// ---------------------------------------------------------------------------
// RpcEnvelope is Clone
// ---------------------------------------------------------------------------

#[test]
fn rpc_envelope_is_clone() {
    let env = encode_which_applications_call();
    let _clone = env.clone();
}
