use dreamvm_test_support::otp_harness::mock::{
    atom_term, binary_str, charlist, ok_reply, proper_list,
};
use erly_etf::Term;
use erly_inspect::app_runtime::{
    AppRuntimeError, ApplicationKey, ApplicationKeyValue, ErrorKey, IntegerOrInfinity, ModCallback,
    TermDescription, parse_get_all_env_reply, parse_get_all_key_reply, parse_get_application_reply,
    parse_get_key_reply, parse_loaded_applications_reply, parse_which_applications_reply,
};

const WHICH_APPLICATIONS: &str = "application:which_applications";
const GET_ALL_ENV: &str = "application:get_all_env";
const GET_ALL_KEY: &str = "application:get_all_key";
const GET_APPLICATION: &str = "application:get_application";
const GET_KEY: &str = "application:get_key";

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

// ---------------------------------------------------------------------------
// which_applications
// ---------------------------------------------------------------------------

#[test]
fn which_applications_charlist_desc_and_vsn() {
    let reply = proper_list(vec![tuple(vec![
        atom_term("kernel"),
        charlist("ERTS  CXC 138 10"),
        charlist("9.2"),
    ])]);
    let entries =
        parse_which_applications_reply(reply, WHICH_APPLICATIONS).expect("which_applications");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name.as_str(), "kernel");
    assert_eq!(entries[0].description, "ERTS  CXC 138 10");
    assert_eq!(entries[0].version, "9.2");
}

#[test]
fn which_applications_binary_desc_and_vsn() {
    let reply = proper_list(vec![tuple(vec![
        atom_term("stdlib"),
        binary_str("ERTS  stdlib"),
        binary_str("5.2"),
    ])]);
    let entries =
        parse_which_applications_reply(reply, WHICH_APPLICATIONS).expect("which_applications");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name.as_str(), "stdlib");
    assert_eq!(entries[0].description, "ERTS  stdlib");
    assert_eq!(entries[0].version, "5.2");
}

#[test]
fn which_applications_empty_list() {
    let reply = Term::Nil;
    let entries =
        parse_which_applications_reply(reply, WHICH_APPLICATIONS).expect("which_applications");
    assert!(entries.is_empty());
}

#[test]
fn which_applications_malformed_entry_not_tuple() {
    // A list containing a non-tuple element.
    let reply = proper_list(vec![atom_term("bad")]);
    let err = parse_which_applications_reply(reply, WHICH_APPLICATIONS).expect_err("should fail");
    match err {
        AppRuntimeError::DecodeKey { call, key, got } => {
            assert_eq!(call, WHICH_APPLICATIONS);
            assert_eq!(key, ErrorKey::WhichApplications);
            assert_eq!(got, TermDescription::Atom("bad".to_owned()));
        }
        other => panic!("expected DecodeKey(WhichApplications), got {other:?}"),
    }
}

#[test]
fn which_applications_malformed_entry_wrong_arity() {
    // A tuple with wrong arity (2 instead of 3).
    let reply = proper_list(vec![tuple(vec![atom_term("kernel"), charlist("desc")])]);
    let err = parse_which_applications_reply(reply, WHICH_APPLICATIONS).expect_err("should fail");
    match err {
        AppRuntimeError::DecodeKey { call, key, got } => {
            assert_eq!(call, WHICH_APPLICATIONS);
            assert_eq!(key, ErrorKey::WhichApplications);
            assert_eq!(got, TermDescription::Tuple(2));
        }
        other => panic!("expected DecodeKey(WhichApplications), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// get_all_env
// ---------------------------------------------------------------------------

#[test]
fn get_all_env_returns_proplist() {
    let reply = proper_list(vec![
        tuple(vec![atom_term("inet_dist_listen_min"), Term::Integer(9100)]),
        tuple(vec![atom_term("error_logger"), atom_term("tty")]),
    ]);
    let pairs = parse_get_all_env_reply(reply, GET_ALL_ENV).expect("get_all_env");
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0].0.as_str(), "inet_dist_listen_min");
    assert!(matches!(pairs[0].1, Term::Integer(9100)));
    assert_eq!(pairs[1].0.as_str(), "error_logger");
    assert!(
        matches!(&pairs[1].1, Term::Atom(a) if a.as_str() == "tty"),
        "the second env pair must retain its value, got {:?}",
        pairs[1].1
    );
}

/// One reply carrying several rows must retain every entry in order.
#[test]
fn which_applications_multiple_rows_preserve_order() {
    let reply = proper_list(vec![
        tuple(vec![
            atom_term("kernel"),
            charlist("ERTS  CXC 138 10"),
            charlist("9.2"),
        ]),
        tuple(vec![
            atom_term("stdlib"),
            binary_str("ERTS  stdlib"),
            binary_str("5.2"),
        ]),
    ]);
    let entries =
        parse_which_applications_reply(reply, WHICH_APPLICATIONS).expect("which_applications");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name.as_str(), "kernel");
    assert_eq!(entries[0].description, "ERTS  CXC 138 10");
    assert_eq!(entries[0].version, "9.2");
    assert_eq!(entries[1].name.as_str(), "stdlib");
    assert_eq!(entries[1].description, "ERTS  stdlib");
    assert_eq!(entries[1].version, "5.2");
}

#[test]
fn get_all_env_empty_for_unknown_app() {
    let reply = Term::Nil;
    let pairs = parse_get_all_env_reply(reply, GET_ALL_ENV).expect("get_all_env");
    assert!(pairs.is_empty());
}

#[test]
fn get_all_env_malformed_entry() {
    // An entry that is not a 2-tuple.
    let reply = proper_list(vec![atom_term("not_a_tuple")]);
    let err = parse_get_all_env_reply(reply, GET_ALL_ENV).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetAllEnv,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// get_all_key
// ---------------------------------------------------------------------------

#[test]
fn get_all_key_undefined_is_none() {
    let reply = atom_term("undefined");
    let result = parse_get_all_key_reply(reply, GET_ALL_KEY).expect("get_all_key");
    assert!(result.is_none());
}

#[test]
fn get_all_key_ok_with_vsn() {
    let kv_list = proper_list(vec![
        tuple(vec![atom_term("vsn"), charlist("9.2")]),
        tuple(vec![atom_term("description"), binary_str("ERTS CXC")]),
    ]);
    let reply = ok_reply(kv_list);
    let result = parse_get_all_key_reply(reply, GET_ALL_KEY).expect("get_all_key");
    let keys = result.expect("should be Some");
    assert_eq!(keys.vsn.as_deref(), Some("9.2"));
    assert_eq!(keys.description.as_deref(), Some("ERTS CXC"));
}

#[test]
fn get_all_key_unknown_keys_go_to_other() {
    let kv_list = proper_list(vec![
        tuple(vec![atom_term("vsn"), charlist("9.2")]),
        tuple(vec![
            atom_term("runtime_dependencies"),
            proper_list(vec![binary_str("erts-13.0")]),
        ]),
    ]);
    let reply = ok_reply(kv_list);
    let result = parse_get_all_key_reply(reply, GET_ALL_KEY).expect("get_all_key");
    let keys = result.expect("should be Some");
    assert_eq!(keys.vsn.as_deref(), Some("9.2"));
    assert_eq!(keys.other.len(), 1);
    assert_eq!(keys.other[0].0.as_str(), "runtime_dependencies");
    assert_eq!(
        keys.other[0].1,
        proper_list(vec![binary_str("erts-13.0")]),
        "the unknown property must retain its value verbatim"
    );
}

#[test]
fn get_all_key_modules_is_atom_list() {
    let mods = proper_list(vec![atom_term("kernel"), atom_term("application")]);
    let kv_list = proper_list(vec![tuple(vec![atom_term("modules"), mods])]);
    let reply = ok_reply(kv_list);
    let result = parse_get_all_key_reply(reply, GET_ALL_KEY).expect("get_all_key");
    let keys = result.expect("should be Some");
    let modules = keys.modules.expect("modules should be Some");
    assert_eq!(modules.len(), 2);
    assert_eq!(modules[0].as_str(), "kernel");
    assert_eq!(modules[1].as_str(), "application");
}

#[test]
fn get_all_key_bad_outer_shape() {
    // Not {ok, ...} or undefined.
    let reply = proper_list(vec![atom_term("kernel")]);
    let err = parse_get_all_key_reply(reply, GET_ALL_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetAllKeyShape,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// get_application
// ---------------------------------------------------------------------------

#[test]
fn get_application_undefined_is_none() {
    let reply = atom_term("undefined");
    let result = parse_get_application_reply(reply, GET_APPLICATION).expect("get_application");
    assert!(result.is_none());
}

#[test]
fn get_application_ok_returns_app_name() {
    let reply = ok_reply(atom_term("kernel"));
    let result = parse_get_application_reply(reply, GET_APPLICATION).expect("get_application");
    let name = result.expect("should be Some");
    assert_eq!(name.as_str(), "kernel");
}

#[test]
fn get_application_bad_shape_is_unexpected_reply() {
    // {error, reason} -- a 2-tuple like the ok envelope, but the tag is
    // not 'ok', so the reply is unexpected rather than decodable.
    let reply = tuple(vec![atom_term("error"), atom_term("reason")]);
    let err = parse_get_application_reply(reply, GET_APPLICATION).expect_err("should fail");
    assert!(
        matches!(err, AppRuntimeError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn get_application_non_atom_inner_is_decode_error() {
    // {ok, 42} -- inner value is not an atom.
    let reply = ok_reply(Term::SmallInteger(42));
    let err = parse_get_application_reply(reply, GET_APPLICATION).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetApplication,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// get_key -- undefined path
// ---------------------------------------------------------------------------

#[test]
fn get_key_undefined_is_none() {
    let reply = atom_term("undefined");
    let result = parse_get_key_reply(reply, ApplicationKey::Vsn, GET_KEY).expect("get_key");
    assert!(result.is_none());
}

// ---------------------------------------------------------------------------
// get_key -- per-key value decoders
// ---------------------------------------------------------------------------

/// `{ok, Value}` wrapper. The `key` argument is documentation-only:
/// it names which key the reply belongs to at the call site for grep-
/// ability; the wire shape itself does not carry the key (the
/// function strips it before replying).
fn get_key_reply(_key: ApplicationKey, value: Term) -> Term {
    ok_reply(value)
}

#[test]
fn get_key_description_returns_string() {
    let reply = get_key_reply(ApplicationKey::Description, charlist("ERTS kernel"));
    let result = parse_get_key_reply(reply, ApplicationKey::Description, GET_KEY).expect("get_key");
    let val = result.expect("should be Some");
    assert!(
        matches!(val, ApplicationKeyValue::String(ref s) if s == "ERTS kernel"),
        "got {val:?}"
    );
}

#[test]
fn get_key_description_binary_form() {
    let reply = get_key_reply(ApplicationKey::Description, binary_str("ERTS kernel"));
    let result = parse_get_key_reply(reply, ApplicationKey::Description, GET_KEY).expect("get_key");
    assert!(matches!(
        result,
        Some(ApplicationKeyValue::String(ref s)) if s == "ERTS kernel"
    ));
}

#[test]
fn get_key_description_malformed() {
    let reply = get_key_reply(ApplicationKey::Description, Term::SmallInteger(42));
    let err =
        parse_get_key_reply(reply, ApplicationKey::Description, GET_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Description),
            ..
        }
    ));
}

#[test]
fn get_key_vsn_charlist() {
    let reply = get_key_reply(ApplicationKey::Vsn, charlist("9.2.1"));
    let result = parse_get_key_reply(reply, ApplicationKey::Vsn, GET_KEY).expect("get_key");
    assert!(matches!(result, Some(ApplicationKeyValue::String(ref s)) if s == "9.2.1"));
}

#[test]
fn get_key_vsn_malformed() {
    let reply = get_key_reply(ApplicationKey::Vsn, Term::SmallInteger(0));
    let err = parse_get_key_reply(reply, ApplicationKey::Vsn, GET_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Vsn),
            ..
        }
    ));
}

#[test]
fn get_key_id_string() {
    let reply = get_key_reply(ApplicationKey::Id, binary_str("my_id"));
    let result = parse_get_key_reply(reply, ApplicationKey::Id, GET_KEY).expect("get_key");
    assert!(matches!(result, Some(ApplicationKeyValue::String(ref s)) if s == "my_id"));
}

#[test]
fn get_key_id_malformed() {
    let reply = get_key_reply(ApplicationKey::Id, Term::Integer(42));
    let err = parse_get_key_reply(reply, ApplicationKey::Id, GET_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Id),
            ..
        }
    ));
}

#[test]
fn get_key_modules_atom_list() {
    let mods = proper_list(vec![atom_term("kernel"), atom_term("code")]);
    let reply = get_key_reply(ApplicationKey::Modules, mods);
    let result = parse_get_key_reply(reply, ApplicationKey::Modules, GET_KEY).expect("get_key");
    let val = result.expect("should be Some");
    match val {
        ApplicationKeyValue::AtomList(atoms) => {
            assert_eq!(atoms.len(), 2);
            assert_eq!(atoms[0].as_str(), "kernel");
            assert_eq!(atoms[1].as_str(), "code");
        }
        _ => panic!("expected AtomList, got {val:?}"),
    }
}

#[test]
fn get_key_modules_malformed() {
    let reply = get_key_reply(ApplicationKey::Modules, atom_term("not_a_list"));
    let err =
        parse_get_key_reply(reply, ApplicationKey::Modules, GET_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Modules),
            ..
        }
    ));
}

#[test]
fn get_key_max_p_integer() {
    let reply = get_key_reply(ApplicationKey::MaxP, Term::Integer(1000));
    let result = parse_get_key_reply(reply, ApplicationKey::MaxP, GET_KEY).expect("get_key");
    assert!(matches!(
        result,
        Some(ApplicationKeyValue::IntegerOrInfinity(
            IntegerOrInfinity::Integer(1000)
        ))
    ));
}

#[test]
fn get_key_max_p_infinity() {
    let reply = get_key_reply(ApplicationKey::MaxP, atom_term("infinity"));
    let result = parse_get_key_reply(reply, ApplicationKey::MaxP, GET_KEY).expect("get_key");
    assert!(matches!(
        result,
        Some(ApplicationKeyValue::IntegerOrInfinity(
            IntegerOrInfinity::Infinity
        ))
    ));
}

#[test]
fn get_key_max_p_malformed() {
    let reply = get_key_reply(ApplicationKey::MaxP, binary_str("not_an_int"));
    let err = parse_get_key_reply(reply, ApplicationKey::MaxP, GET_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::MaxP),
            ..
        }
    ));
}

#[test]
fn get_key_max_t_integer() {
    let reply = get_key_reply(ApplicationKey::MaxT, Term::SmallInteger(100));
    let result = parse_get_key_reply(reply, ApplicationKey::MaxT, GET_KEY).expect("get_key");
    assert!(matches!(
        result,
        Some(ApplicationKeyValue::IntegerOrInfinity(
            IntegerOrInfinity::Integer(100)
        ))
    ));
}

#[test]
fn get_key_max_t_malformed() {
    let reply = get_key_reply(ApplicationKey::MaxT, atom_term("nope"));
    let err = parse_get_key_reply(reply, ApplicationKey::MaxT, GET_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::MaxT),
            ..
        }
    ));
}

#[test]
fn get_key_max_t_infinity() {
    let reply = get_key_reply(ApplicationKey::MaxT, atom_term("infinity"));
    let result = parse_get_key_reply(reply, ApplicationKey::MaxT, GET_KEY).expect("get_key");
    assert!(matches!(
        result,
        Some(ApplicationKeyValue::IntegerOrInfinity(
            IntegerOrInfinity::Infinity
        ))
    ));
}

#[test]
fn get_key_registered_atom_list() {
    let names = proper_list(vec![atom_term("kernel_sup"), atom_term("code_server")]);
    let reply = get_key_reply(ApplicationKey::Registered, names);
    let result = parse_get_key_reply(reply, ApplicationKey::Registered, GET_KEY).expect("get_key");
    match result {
        Some(ApplicationKeyValue::AtomList(atoms)) => {
            assert_eq!(
                atoms.iter().map(|a| a.as_str()).collect::<Vec<_>>(),
                ["kernel_sup", "code_server"],
                "the decoded list must preserve both supplied names in order"
            );
        }
        other => panic!("expected AtomList, got {other:?}"),
    }
}

#[test]
fn get_key_registered_malformed() {
    let reply = get_key_reply(ApplicationKey::Registered, atom_term("not_a_list"));
    let err =
        parse_get_key_reply(reply, ApplicationKey::Registered, GET_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Registered),
            ..
        }
    ));
}

#[test]
fn get_key_included_applications() {
    let reply = get_key_reply(ApplicationKey::IncludedApplications, Term::Nil);
    let result =
        parse_get_key_reply(reply, ApplicationKey::IncludedApplications, GET_KEY).expect("get_key");
    assert!(matches!(
        result,
        Some(ApplicationKeyValue::AtomList(ref v)) if v.is_empty()
    ));
}

#[test]
fn get_key_included_applications_malformed() {
    let reply = get_key_reply(ApplicationKey::IncludedApplications, Term::Integer(0));
    let err = parse_get_key_reply(reply, ApplicationKey::IncludedApplications, GET_KEY)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::IncludedApplications),
            ..
        }
    ));
}

#[test]
fn get_key_optional_applications() {
    let apps = proper_list(vec![atom_term("some_opt_app")]);
    let reply = get_key_reply(ApplicationKey::OptionalApplications, apps);
    let result =
        parse_get_key_reply(reply, ApplicationKey::OptionalApplications, GET_KEY).expect("get_key");
    match result {
        Some(ApplicationKeyValue::AtomList(atoms)) => {
            assert_eq!(
                atoms.iter().map(|a| a.as_str()).collect::<Vec<_>>(),
                ["some_opt_app"],
                "the single-element list must decode without extra entries"
            );
        }
        other => panic!("expected AtomList, got {other:?}"),
    }
}

#[test]
fn get_key_optional_applications_malformed() {
    let reply = get_key_reply(ApplicationKey::OptionalApplications, atom_term("garbage"));
    let err = parse_get_key_reply(reply, ApplicationKey::OptionalApplications, GET_KEY)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::OptionalApplications),
            ..
        }
    ));
}

#[test]
fn get_key_applications_atom_list() {
    let apps = proper_list(vec![atom_term("erts")]);
    let reply = get_key_reply(ApplicationKey::Applications, apps);
    let result =
        parse_get_key_reply(reply, ApplicationKey::Applications, GET_KEY).expect("get_key");
    match result {
        Some(ApplicationKeyValue::AtomList(atoms)) => {
            assert_eq!(
                atoms.iter().map(|a| a.as_str()).collect::<Vec<_>>(),
                ["erts"],
                "the single-element list must decode without extra entries"
            );
        }
        other => panic!("expected AtomList, got {other:?}"),
    }
}

#[test]
fn get_key_applications_malformed() {
    let reply = get_key_reply(ApplicationKey::Applications, Term::Integer(123));
    let err =
        parse_get_key_reply(reply, ApplicationKey::Applications, GET_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Applications),
            ..
        }
    ));
}

#[test]
fn get_key_env_proplist() {
    let pairs = proper_list(vec![tuple(vec![atom_term("port"), Term::Integer(8080)])]);
    let reply = get_key_reply(ApplicationKey::Env, pairs);
    let result = parse_get_key_reply(reply, ApplicationKey::Env, GET_KEY).expect("get_key");
    match result {
        Some(ApplicationKeyValue::Env(kvs)) => {
            assert_eq!(kvs.len(), 1);
            assert_eq!(kvs[0].0.as_str(), "port");
            assert!(
                matches!(&kvs[0].1, Term::Integer(8080)),
                "the env pair must retain its value, got {:?}",
                kvs[0].1
            );
        }
        other => panic!("expected Env, got {other:?}"),
    }
}

#[test]
fn get_key_env_malformed() {
    let reply = get_key_reply(ApplicationKey::Env, atom_term("not_a_list"));
    let err = parse_get_key_reply(reply, ApplicationKey::Env, GET_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Env),
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// mod callback
// ---------------------------------------------------------------------------

#[test]
fn get_key_mod_nil_is_library() {
    // mod = [] (library application)
    let reply = get_key_reply(ApplicationKey::Mod, Term::Nil);
    let result = parse_get_key_reply(reply, ApplicationKey::Mod, GET_KEY).expect("get_key");
    assert!(
        matches!(result, Some(ApplicationKeyValue::Mod(None))),
        "expected Mod(None) for library, got {result:?}"
    );
}

#[test]
fn get_key_mod_with_callback() {
    // {kernel, []} -- args is an empty list term (Term::Nil after encoding).
    let args = proper_list(vec![]);
    let reply = get_key_reply(ApplicationKey::Mod, tuple(vec![atom_term("kernel"), args]));
    let result = parse_get_key_reply(reply, ApplicationKey::Mod, GET_KEY).expect("get_key");
    match result {
        Some(ApplicationKeyValue::Mod(Some(ModCallback { module, args }))) => {
            assert_eq!(module.as_str(), "kernel");
            assert_eq!(args, Term::Nil);
        }
        other => panic!("expected Mod(Some(ModCallback)), got {other:?}"),
    }
}

#[test]
fn get_key_mod_with_args() {
    // {mymod, [42]} -- args is a proper list term; the whole list is the StartArgs term.
    let args = proper_list(vec![Term::SmallInteger(42)]);
    let reply = get_key_reply(ApplicationKey::Mod, tuple(vec![atom_term("mymod"), args]));
    let result = parse_get_key_reply(reply, ApplicationKey::Mod, GET_KEY).expect("get_key");
    match result {
        Some(ApplicationKeyValue::Mod(Some(ModCallback { module, args }))) => {
            assert_eq!(module.as_str(), "mymod");
            assert_eq!(
                args,
                Term::List {
                    elements: vec![Term::SmallInteger(42)],
                    tail: Box::new(Term::Nil),
                }
            );
        }
        other => panic!("expected Mod(Some(ModCallback)), got {other:?}"),
    }
}

#[test]
fn get_key_mod_malformed() {
    // A random atom -- neither the library form [] nor a
    // {Module, StartArgs} tuple (StartArgs itself may be any term).
    let reply = get_key_reply(ApplicationKey::Mod, atom_term("garbage"));
    let err = parse_get_key_reply(reply, ApplicationKey::Mod, GET_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Mod),
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// start_phases
// ---------------------------------------------------------------------------

#[test]
fn get_key_start_phases_undefined_is_none() {
    let reply = get_key_reply(ApplicationKey::StartPhases, atom_term("undefined"));
    let result = parse_get_key_reply(reply, ApplicationKey::StartPhases, GET_KEY).expect("get_key");
    assert!(
        matches!(result, Some(ApplicationKeyValue::StartPhases(None))),
        "expected StartPhases(None), got {result:?}"
    );
}

#[test]
fn get_key_start_phases_list() {
    // [{init, []}] -- phase args is an empty list (Term::Nil); stored as-is.
    let phase_args = proper_list(vec![]);
    let phases = proper_list(vec![tuple(vec![atom_term("init"), phase_args])]);
    let reply = get_key_reply(ApplicationKey::StartPhases, phases);
    let result = parse_get_key_reply(reply, ApplicationKey::StartPhases, GET_KEY).expect("get_key");
    match result {
        Some(ApplicationKeyValue::StartPhases(Some(v))) => {
            assert_eq!(v.len(), 1);
            assert_eq!(v[0].phase.as_str(), "init");
            assert_eq!(v[0].args, Term::Nil);
        }
        other => panic!("expected StartPhases(Some(_)), got {other:?}"),
    }
}

#[test]
fn get_key_start_phases_malformed() {
    // A tuple is not a valid start_phases shape.
    let reply = get_key_reply(ApplicationKey::StartPhases, tuple(vec![atom_term("bad")]));
    let err =
        parse_get_key_reply(reply, ApplicationKey::StartPhases, GET_KEY).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::StartPhases),
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// decode_mod_callback: non-list StartArgs are valid (term() per OTP spec)
// ---------------------------------------------------------------------------

#[test]
fn get_key_mod_non_list_args_accepted() {
    // {kernel, 42} -- StartArgs is an integer. Per application.erl:88-93,
    // StartArgs :: term(), so any Erlang term is valid. application_controller
    // stores it verbatim with no list validation. The decoder accepts it.
    let mod_term = tuple(vec![atom_term("kernel"), Term::SmallInteger(42)]);
    let reply = get_key_reply(ApplicationKey::Mod, mod_term);
    let result = parse_get_key_reply(reply, ApplicationKey::Mod, GET_KEY).expect("get_key");
    match result {
        Some(ApplicationKeyValue::Mod(Some(ModCallback { module, args }))) => {
            assert_eq!(module.as_str(), "kernel");
            assert_eq!(args, Term::SmallInteger(42));
        }
        other => panic!(
            "expected Mod(Some(ModCallback {{ .., args: SmallInteger(42) }})), got {other:?}"
        ),
    }
}

#[test]
fn get_key_mod_atom_second_elem_accepted() {
    // {myapp, bad_args} -- StartArgs is an atom. Also valid per the term() spec.
    let mod_term = tuple(vec![atom_term("myapp"), atom_term("bad_args")]);
    let reply = get_key_reply(ApplicationKey::Mod, mod_term);
    let result = parse_get_key_reply(reply, ApplicationKey::Mod, GET_KEY).expect("get_key");
    match result {
        Some(ApplicationKeyValue::Mod(Some(ModCallback { module, args }))) => {
            assert_eq!(module.as_str(), "myapp");
            assert_eq!(args, atom_term("bad_args"));
        }
        other => panic!("expected Mod(Some(ModCallback {{ .., args: Atom }})), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// decode_start_phases: non-tuple element in list
// ---------------------------------------------------------------------------

#[test]
fn get_key_start_phases_non_tuple_element_fails_loud() {
    // A list containing a bare atom instead of a {phase, args} tuple.
    // The parser calls expect_tuple_ref on each element; a bare atom fails it.
    let bad_phases = proper_list(vec![atom_term("bad_element")]);
    let reply = get_key_reply(ApplicationKey::StartPhases, bad_phases);
    let err =
        parse_get_key_reply(reply, ApplicationKey::StartPhases, GET_KEY).expect_err("should fail");
    assert!(
        matches!(
            err,
            AppRuntimeError::DecodeKey {
                key: ErrorKey::GetKey(ApplicationKey::StartPhases),
                ..
            }
        ),
        "expected DecodeKey(GetKey(StartPhases)), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// get_key bad outer shape
// ---------------------------------------------------------------------------

#[test]
fn get_key_badrpc_outer_tuple_surfaces_bad_rpc() {
    // {badrpc, something} surfaces as BadRpc: the badrpc check fires
    // before the shape check.
    let reply = tuple(vec![atom_term("badrpc"), atom_term("something")]);
    let err = parse_get_key_reply(reply, ApplicationKey::Vsn, GET_KEY).expect_err("should fail");
    assert!(
        matches!(err, AppRuntimeError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// decode_string charlist failure modes
// ---------------------------------------------------------------------------

#[test]
fn decode_string_bad_codepoint_shape_fails_loud() {
    // A charlist element that is not a non-negative integer (here, an atom)
    // is a wire-shape mismatch: silently dropping it would return a string
    // that misrepresents the source. Previously: `_ => {}` swallowed.
    // Now: typed `DecodeKey` with the offending term's description.
    let bad_charlist = proper_list(vec![
        Term::SmallInteger(65), // 'A'
        atom_term("not_an_integer"),
    ]);
    // Exercise via `get_key` description, which routes through `decode_string`.
    let reply = ok_reply(bad_charlist);
    let err =
        parse_get_key_reply(reply, ApplicationKey::Description, GET_KEY).expect_err("should fail");
    assert!(
        matches!(
            err,
            AppRuntimeError::DecodeKey {
                key: ErrorKey::GetKey(ApplicationKey::Description),
                ..
            }
        ),
        "expected DecodeKey(GetKey(Description)), got {err:?}"
    );
}

#[test]
fn decode_string_invalid_codepoint_fails_loud() {
    // A surrogate half is a numeric Unicode value that is not a valid
    // scalar, so `char::from_u32` returns None. Values above 0x10FFFF
    // fail the same way. Previously such codepoints were silently dropped.
    let bad_charlist = proper_list(vec![Term::SmallInteger(65), Term::Integer(0xD800)]);
    let reply = ok_reply(bad_charlist);
    let err =
        parse_get_key_reply(reply, ApplicationKey::Description, GET_KEY).expect_err("should fail");
    assert!(
        matches!(
            err,
            AppRuntimeError::DecodeKey {
                key: ErrorKey::GetKey(ApplicationKey::Description),
                ..
            }
        ),
        "expected DecodeKey(GetKey(Description)), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// TermDescription coverage
// ---------------------------------------------------------------------------

#[test]
fn term_description_display_variants() {
    assert_eq!(
        TermDescription::Atom("foo".into()).to_string(),
        "atom `foo`"
    );
    assert_eq!(TermDescription::Integer(42).to_string(), "integer 42");
    assert_eq!(TermDescription::Tuple(3).to_string(), "tuple/3");
    assert_eq!(TermDescription::List { length: 2 }.to_string(), "list(2)");
    assert_eq!(TermDescription::Map { entries: 4 }.to_string(), "map(4)");
    assert_eq!(
        TermDescription::Binary { bytes: 8 }.to_string(),
        "binary(8)"
    );
    assert_eq!(TermDescription::Pid.to_string(), "pid");
    assert_eq!(TermDescription::OtherShape.to_string(), "other term shape");
}

// ===========================================================================
// BadRpc detection -- every parse_*_reply must surface AppRuntimeError::BadRpc
// before attempting shape-level decoding.
//
// OTP's rpc:call/4 produces {badrpc, Reason} in two places: the remote
// rex wraps a crash of the executed call (rpc.erl::execute_call/3, lines
// 306-323), and the caller side wraps an unreachable peer (rpc_check/1,
// lines 591-592, the nodedown atom). Without first-check detection, a
// {badrpc, nodedown} tuple would either decode as `Ok(...)` via fabrication
// or be swallowed as `UnexpectedReply` -- both discard the typed source.
// ===========================================================================

/// Build a `{badrpc, Reason}` envelope.
fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

/// Build a `{'EXIT', Reason}` tuple (common inner shape for badrpc envelopes).
fn exit_tuple(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("EXIT"), reason])
}

// ---- which_applications ----

#[test]
fn which_applications_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_which_applications_reply(reply, WHICH_APPLICATIONS).unwrap_err();
    let AppRuntimeError::BadRpc { call, reason } = err else {
        panic!("expected BadRpc, got {err:?}");
    };
    assert_eq!(call, "application:which_applications");
    assert_eq!(*reason, atom_term("nodedown"));
}

#[test]
fn which_applications_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("system_limit"));
    let err =
        parse_which_applications_reply(badrpc(reason.clone()), WHICH_APPLICATIONS).unwrap_err();
    let AppRuntimeError::BadRpc { call, reason: got } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(call, "application:which_applications");
    assert_eq!(*got, reason);
}

// ---- loaded_applications (delegates to parse_which_applications_reply,
//      but exposes a distinct call label "application:loaded_applications";
//      the BadRpc check fires inside the delegate, so the label comes through
//      only because parse_loaded_applications_reply passes the correct string)
// ----

#[test]
fn loaded_applications_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_loaded_applications_reply(reply).unwrap_err();
    assert!(
        matches!(
            err,
            AppRuntimeError::BadRpc {
                call: "application:loaded_applications",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn loaded_applications_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("system_limit"));
    let err = parse_loaded_applications_reply(badrpc(reason.clone())).unwrap_err();
    let AppRuntimeError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

// ---- get_all_env ----

#[test]
fn get_all_env_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_get_all_env_reply(reply, GET_ALL_ENV).unwrap_err();
    assert!(
        matches!(
            err,
            AppRuntimeError::BadRpc {
                call: "application:get_all_env",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn get_all_env_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("system_limit"));
    let err = parse_get_all_env_reply(badrpc(reason.clone()), GET_ALL_ENV).unwrap_err();
    let AppRuntimeError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

// ---- get_all_key ----

#[test]
fn get_all_key_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_get_all_key_reply(reply, GET_ALL_KEY).unwrap_err();
    assert!(
        matches!(
            err,
            AppRuntimeError::BadRpc {
                call: "application:get_all_key",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn get_all_key_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("system_limit"));
    let err = parse_get_all_key_reply(badrpc(reason.clone()), GET_ALL_KEY).unwrap_err();
    let AppRuntimeError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

// ---- get_application ----

#[test]
fn get_application_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_get_application_reply(reply, GET_APPLICATION).unwrap_err();
    let AppRuntimeError::BadRpc { call, reason } = err else {
        panic!("expected BadRpc, got {err:?}");
    };
    assert_eq!(call, "application:get_application");
    assert_eq!(*reason, atom_term("nodedown"));
}

#[test]
fn get_application_badrpc_exit_preserves_reason() {
    let reason = exit_tuple(atom_term("system_limit"));
    let err = parse_get_application_reply(badrpc(reason.clone()), GET_APPLICATION).unwrap_err();
    let AppRuntimeError::BadRpc { call, reason: got } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(call, "application:get_application");
    assert_eq!(*got, reason);
}
