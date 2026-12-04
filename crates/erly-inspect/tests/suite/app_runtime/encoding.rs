use erly_etf::Term;
use erly_inspect::app_runtime::{
    AppEnv, AppTimeout, ApplicationKey, AppsArg, PidOrModule, RestartType, SetEnvOpts, StartMode,
    encode_ensure_all_started_call, encode_ensure_all_started_with_mode_call,
    encode_ensure_all_started_with_type_call, encode_ensure_started_call,
    encode_ensure_started_with_type_call, encode_get_all_env_call, encode_get_all_key_call,
    encode_get_application_call, encode_get_key_call, encode_load_call,
    encode_loaded_applications_call, encode_permit_call, encode_set_env_call,
    encode_set_env_kv_call, encode_set_env_kv_with_opts_call, encode_set_env_with_opts_call,
    encode_start_call, encode_start_with_type_call, encode_stop_call, encode_unload_call,
    encode_unset_env_call, encode_unset_env_with_opts_call, encode_which_applications_call,
    encode_which_applications_with_timeout_call,
};
use erly_symbols::{Atom, Pid};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, tail } => {
            assert_eq!(**tail, Term::Nil, "list must be proper: {t:?}");
            elements.as_slice()
        }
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
fn which_applications_with_timeout_bigint_args_contains_bigint() {
    // Above i32::MAX the timeout switches to the unsigned BigInt carrier
    // (see `AppTimeout::to_term`); the envelope must carry it verbatim.
    let env = encode_which_applications_with_timeout_call(AppTimeout::Millis(u32::MAX));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "expected one arg (the timeout)");
    let Term::BigInt(b) = &elems[0] else {
        panic!("expected BigInt for Millis(u32::MAX), got {:?}", elems[0])
    };
    assert_eq!(b.sign, erly_etf::Sign::Positive);
    assert_eq!(b.digits, u32::MAX.to_le_bytes());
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

#[test]
fn get_all_key_label() {
    let env = encode_get_all_key_call(Atom::known("stdlib"));
    assert_eq!(env.label, "application:get_all_key");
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
    assert_eq!(env.label, "application:get_key");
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

// ---------------------------------------------------------------------------
// load / unload
// ---------------------------------------------------------------------------

#[test]
fn load_module_function_and_args() {
    let env = encode_load_call(Atom::known("kernel"));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "load");
    assert_eq!(env.label, "application:load");
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel")]);
}

#[test]
fn unload_module_function_and_args() {
    let env = encode_unload_call(Atom::known("kernel"));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "unload");
    assert_eq!(env.label, "application:unload");
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel")]);
}

// ---------------------------------------------------------------------------
// start / stop
// ---------------------------------------------------------------------------

#[test]
fn start_module_function_and_args() {
    let env = encode_start_call(Atom::known("kernel"));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "start");
    assert_eq!(env.label, "application:start");
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel")]);
}

#[test]
fn start_with_type_args_carry_restart_type() {
    let env = encode_start_with_type_call(Atom::known("kernel"), RestartType::Permanent);
    assert_eq!(env.function.as_str(), "start");
    assert_eq!(env.label, "application:start/2");
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel"), atom_term("permanent")]);
}

#[test]
fn stop_module_function_and_args() {
    let env = encode_stop_call(Atom::known("kernel"));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "stop");
    assert_eq!(env.label, "application:stop");
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel")]);
}

// ---------------------------------------------------------------------------
// ensure_started
// ---------------------------------------------------------------------------

#[test]
fn ensure_started_module_function_and_args() {
    let env = encode_ensure_started_call(Atom::known("kernel"));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "ensure_started");
    assert_eq!(env.label, "application:ensure_started");
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel")]);
}

#[test]
fn ensure_started_with_type_args_carry_restart_type() {
    let env = encode_ensure_started_with_type_call(Atom::known("kernel"), RestartType::Transient);
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "ensure_started");
    assert_eq!(env.label, "application:ensure_started/2");
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel"), atom_term("transient")]);
}

// ---------------------------------------------------------------------------
// ensure_all_started
// ---------------------------------------------------------------------------

#[test]
fn ensure_all_started_one_app_is_bare_atom() {
    let env = encode_ensure_all_started_call(AppsArg::One(Atom::known("kernel")));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "ensure_all_started");
    assert_eq!(env.label, "application:ensure_all_started");
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel")]);
}

#[test]
fn ensure_all_started_many_apps_is_proper_list() {
    let env = encode_ensure_all_started_call(AppsArg::Many(vec![
        Atom::known("kernel"),
        Atom::known("stdlib"),
    ]));
    let args = extract_list_elements(&env.args);
    assert_eq!(args.len(), 1);
    let apps = extract_list_elements(&args[0]);
    assert_eq!(apps, &[atom_term("kernel"), atom_term("stdlib")]);
}

#[test]
fn ensure_all_started_empty_many_apps_is_canonical_nil() {
    let env = encode_ensure_all_started_call(AppsArg::Many(vec![]));
    let args = extract_list_elements(&env.args);
    assert_eq!(args.len(), 1);
    assert!(
        matches!(args[0], Term::Nil),
        "empty Many -> canonical Nil apps list, got {:?}",
        args[0]
    );
}

#[test]
fn ensure_all_started_with_type_args() {
    let env = encode_ensure_all_started_with_type_call(
        AppsArg::One(Atom::known("kernel")),
        RestartType::Temporary,
    );
    assert_eq!(env.label, "application:ensure_all_started/2");
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel"), atom_term("temporary")]);
}

#[test]
fn ensure_all_started_with_mode_args() {
    let env = encode_ensure_all_started_with_mode_call(
        AppsArg::One(Atom::known("kernel")),
        RestartType::Temporary,
        StartMode::Concurrent,
    );
    assert_eq!(env.label, "application:ensure_all_started/3");
    let args = extract_list_elements(&env.args);
    assert_eq!(
        args,
        &[
            atom_term("kernel"),
            atom_term("temporary"),
            atom_term("concurrent")
        ]
    );
}

#[test]
fn ensure_all_started_with_serial_mode_args() {
    let env = encode_ensure_all_started_with_mode_call(
        AppsArg::One(Atom::known("kernel")),
        RestartType::Temporary,
        StartMode::Serial,
    );
    assert_eq!(env.label, "application:ensure_all_started/3");
    let args = extract_list_elements(&env.args);
    assert_eq!(
        args,
        &[
            atom_term("kernel"),
            atom_term("temporary"),
            atom_term("serial")
        ]
    );
}

// ---------------------------------------------------------------------------
// permit
// ---------------------------------------------------------------------------

#[test]
fn permit_true_args() {
    let env = encode_permit_call(Atom::known("kernel"), true);
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "permit");
    assert_eq!(env.label, "application:permit");
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel"), atom_term("true")]);
}

#[test]
fn permit_false_args() {
    let env = encode_permit_call(Atom::known("kernel"), false);
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel"), atom_term("false")]);
}

// ---------------------------------------------------------------------------
// set_env
// ---------------------------------------------------------------------------

#[test]
fn set_env_config_shape() {
    let env = encode_set_env_call(vec![AppEnv {
        application: Atom::known("kernel"),
        env: vec![(Atom::known("logger_level"), atom_term("debug"))],
    }]);
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "set_env");
    assert_eq!(env.label, "application:set_env");
    // args is [Config] -- one argument to set_env/1, itself a list.
    let call_args = extract_list_elements(&env.args);
    assert_eq!(call_args.len(), 1);
    let config = extract_list_elements(&call_args[0]);
    assert_eq!(config.len(), 1);
    let Term::Tuple(entry) = &config[0] else {
        panic!("expected {{App, Env}} tuple, got {:?}", config[0]);
    };
    assert_eq!(entry.len(), 2, "{{App, Env}} tuple arity 2");
    assert_eq!(entry[0], atom_term("kernel"));
    let env_pairs = extract_list_elements(&entry[1]);
    assert_eq!(env_pairs.len(), 1);
    let Term::Tuple(pair) = &env_pairs[0] else {
        panic!("expected {{Key, Value}} tuple, got {:?}", env_pairs[0]);
    };
    assert_eq!(pair.len(), 2, "{{Key, Value}} tuple arity 2");
    assert_eq!(pair[0], atom_term("logger_level"));
    assert_eq!(pair[1], atom_term("debug"));
}

#[test]
fn set_env_config_moves_nested_values_into_envelope() {
    let bytes = vec![7; 1024];
    let original_ptr = bytes.as_ptr();
    let env = encode_set_env_call(vec![AppEnv {
        application: Atom::known("kernel"),
        env: vec![(Atom::known("payload"), Term::Binary(bytes))],
    }]);

    let call_args = extract_list_elements(&env.args);
    let config = extract_list_elements(&call_args[0]);
    let Term::Tuple(entry) = &config[0] else {
        panic!("expected {{App, Env}} tuple");
    };
    let env_pairs = extract_list_elements(&entry[1]);
    let Term::Tuple(pair) = &env_pairs[0] else {
        panic!("expected {{Key, Value}} tuple");
    };
    assert_eq!(pair.len(), 2, "{{Key, Value}} tuple arity 2");
    assert_eq!(pair[0], atom_term("payload"));
    let Term::Binary(encoded) = &pair[1] else {
        panic!("expected binary environment value");
    };
    assert_eq!(encoded.as_ptr(), original_ptr, "value must move, not copy");
    assert_eq!(encoded.len(), 1024);
    assert!(encoded.iter().all(|b| *b == 7));
}

#[test]
fn set_env_with_opts_carries_opts() {
    let env = encode_set_env_with_opts_call(
        vec![],
        SetEnvOpts {
            timeout: Some(AppTimeout::Millis(1000)),
            persistent: Some(true),
        },
    );
    assert_eq!(env.label, "application:set_env/2");
    let args = extract_list_elements(&env.args);
    assert_eq!(args.len(), 2);
    assert!(matches!(args[0], Term::Nil), "empty Config -> Nil");
    let opts = extract_list_elements(&args[1]);
    assert_eq!(opts.len(), 2);
    let Term::Tuple(timeout_pair) = &opts[0] else {
        panic!("expected {{timeout, _}} tuple");
    };
    assert_eq!(timeout_pair.len(), 2, "option tuple arity 2");
    assert_eq!(timeout_pair[0], atom_term("timeout"));
    assert_eq!(timeout_pair[1], Term::Integer(1000));
    let Term::Tuple(persistent_pair) = &opts[1] else {
        panic!("expected {{persistent, _}} tuple");
    };
    assert_eq!(persistent_pair.len(), 2, "option tuple arity 2");
    assert_eq!(persistent_pair[0], atom_term("persistent"));
    assert_eq!(persistent_pair[1], atom_term("true"));
}

#[test]
fn set_env_with_opts_omits_unset_fields() {
    let env = encode_set_env_with_opts_call(vec![], SetEnvOpts::default());
    assert_eq!(env.label, "application:set_env/2");
    let args = extract_list_elements(&env.args);
    assert_eq!(args.len(), 2, "Config + Opts");
    assert!(matches!(args[0], Term::Nil), "empty Config -> Nil");
    assert!(
        matches!(args[1], Term::Nil),
        "no opts set -> empty proplist"
    );
}

#[test]
fn set_env_kv_args() {
    let env = encode_set_env_kv_call(Atom::known("kernel"), Atom::known("k"), Term::Integer(1));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "set_env");
    assert_eq!(env.label, "application:set_env/3");
    let args = extract_list_elements(&env.args);
    assert_eq!(
        args,
        &[atom_term("kernel"), atom_term("k"), Term::Integer(1)]
    );
}

#[test]
fn set_env_kv_with_opts_args() {
    let env = encode_set_env_kv_with_opts_call(
        Atom::known("kernel"),
        Atom::known("k"),
        Term::Integer(1),
        SetEnvOpts {
            timeout: Some(AppTimeout::Infinity),
            persistent: None,
        },
    );
    assert_eq!(env.label, "application:set_env/4");
    let args = extract_list_elements(&env.args);
    assert_eq!(args.len(), 4, "app, key, value, opts");
    assert_eq!(
        args[..3],
        [atom_term("kernel"), atom_term("k"), Term::Integer(1)],
        "app, key, and value must encode verbatim"
    );
    let opts = extract_list_elements(&args[3]);
    assert_eq!(opts.len(), 1, "only timeout was set");
    let Term::Tuple(timeout_pair) = &opts[0] else {
        panic!("expected {{timeout, _}} tuple");
    };
    assert_eq!(timeout_pair.len(), 2);
    assert_eq!(timeout_pair[0], atom_term("timeout"));
    assert_eq!(timeout_pair[1], atom_term("infinity"));
}

// ---------------------------------------------------------------------------
// unset_env
// ---------------------------------------------------------------------------

#[test]
fn unset_env_args() {
    let env = encode_unset_env_call(Atom::known("kernel"), Atom::known("k"));
    assert_eq!(env.module.as_str(), "application");
    assert_eq!(env.function.as_str(), "unset_env");
    assert_eq!(env.label, "application:unset_env");
    let args = extract_list_elements(&env.args);
    assert_eq!(args, &[atom_term("kernel"), atom_term("k")]);
}

#[test]
fn unset_env_with_opts_args() {
    let env = encode_unset_env_with_opts_call(
        Atom::known("kernel"),
        Atom::known("k"),
        SetEnvOpts {
            timeout: None,
            persistent: Some(false),
        },
    );
    assert_eq!(env.label, "application:unset_env/3");
    let args = extract_list_elements(&env.args);
    assert_eq!(args.len(), 3);
    let opts = extract_list_elements(&args[2]);
    assert_eq!(opts.len(), 1);
    let Term::Tuple(persistent_pair) = &opts[0] else {
        panic!("expected {{persistent, _}} tuple");
    };
    assert_eq!(persistent_pair.len(), 2);
    assert_eq!(persistent_pair[0], atom_term("persistent"));
    assert_eq!(persistent_pair[1], atom_term("false"));
}
