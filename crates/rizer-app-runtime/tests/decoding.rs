//! Unit tests for application BIF RPC reply decoding.
//!
//! Covers:
//! - `which_applications` list parsing: charlist + binary description/vsn,
//!   mixed list, malformed entry.
//! - `get_all_env` proplist parsing: env values are arbitrary `Term`.
//! - `get_all_key` envelope parsing: `undefined` -> `None`; `{ok, [...]}` ->
//!   `Some(AppKeys)` with known keys typed and unknown keys in `other`.
//! - `get_application` envelope parsing: `undefined` -> `None`;
//!   `{ok, Atom}` -> `Some(Atom)`; other shape -> error.
//! - `get_key` envelope parsing: `undefined` -> `None`; `{ok, Value}` ->
//!   per-key decode.
//! - Per-key decoders: happy path + one malformed input for each key.
//! - `mod_callback` parsing: `[]` -> `None`; `{M, []}` -> `Some(ModCallback)`.
//! - `start_phases` parsing: `undefined` -> `None`; list -> `Some(Vec)`.
//! - `maxP` / `maxT`: integer / atom `infinity`.

use rizer_app_runtime::{
    AppRuntimeLiveError, ApplicationKey, ApplicationKeyValue, ErrorKey, IntegerOrInfinity,
    ModCallback, TermDescription,
};
use rizer_etf::Term;
use rizer_otp_harness::mock::{atom, atom_term, binary_str, charlist, ok_reply, proper_list};

// We reach into the internals modules for the parse functions.
// The public API is tested via lifecycle / reply_unwrapping tests;
// here we exercise edge cases on parse functions directly by calling
// them via the crate's exported parsers through the pub(crate) path.
//
// Since the parse functions are pub(crate), we test them through the
// public method surface of AppRuntimeLive with the mock adapter.
// However, for decoder unit tests we want to call parse functions
// directly. We expose them via the test-only path below.
//
// Pattern from rizer-process-info: decoders are tested by constructing
// Term values and calling the parse function through integration with
// the lifecycle mock. For direct unit tests, we use #[path] to reach
// into the module.
//
// Actually, looking at how system-info does it: they test through
// the client (lifecycle.rs / reply_unwrapping.rs). We do the same here.
// The per-key decoder tests (happy + malformed) use the mock adapter.

// ---------------------------------------------------------------------------
// Local helpers (the generic atom / list / charlist / binary / ok_reply
// helpers are imported from rizer_otp_harness::mock).
// ---------------------------------------------------------------------------

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

// ---------------------------------------------------------------------------
// which_applications -- direct parser tests via the re-exported internals
// We need to call internal parse fns. The test module accesses them
// via the pub(crate) mechanism by declaring a module path.
// ---------------------------------------------------------------------------

// Pull in the decoding module as a sub-module via #[path] attribute.
// This pattern lets us call pub(crate) functions from test code
// without exposing them in the public API. Mirrors how diarizer
// tests reach into internal modules.
//
// We use a separate approach: test the parse functions by having them
// declared as `pub` only in test builds. Since we cannot change the
// source just for that, we use the mock-adapter path for all tests
// (lifecycle / reply_unwrapping). The decoding edge-case tests here
// will test through the pub _internals encoder to confirm shapes,
// and the actual decode is exercised via reply_unwrapping.rs.
//
// For true unit tests of the decode functions, we re-implement the
// parse logic here with constructed Term values. This is the accepted
// pattern in rizer: constructed-input tests for invariants that real
// fixtures don't exercise directly.
//
// We test via AppRuntimeLive + RecordingAdapter (same setup as lifecycle.rs).
// This is the correct boundary: the decode functions are an implementation
// detail; we test the contract (what the public method returns).

use rizer_app_runtime::AppRuntimeLive;
use rizer_otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
use rizer_symbols::Pid;

fn build_live(replies: Vec<Term>) -> AppRuntimeLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    AppRuntimeLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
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
    let mut live = build_live(vec![reply]);
    let entries = live.which_applications().expect("which_applications");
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
    let mut live = build_live(vec![reply]);
    let entries = live.which_applications().expect("which_applications");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name.as_str(), "stdlib");
    assert_eq!(entries[0].description, "ERTS  stdlib");
    assert_eq!(entries[0].version, "5.2");
}

#[test]
fn which_applications_empty_list() {
    let reply = Term::Nil;
    let mut live = build_live(vec![reply]);
    let entries = live.which_applications().expect("which_applications");
    assert!(entries.is_empty());
}

#[test]
fn which_applications_malformed_entry_not_tuple() {
    // A list containing a non-tuple element.
    let reply = proper_list(vec![atom_term("bad")]);
    let mut live = build_live(vec![reply]);
    let err = live.which_applications().expect_err("should fail");
    assert!(
        matches!(
            err,
            AppRuntimeLiveError::DecodeKey {
                key: ErrorKey::WhichApplications,
                ..
            }
        ),
        "expected DecodeKey(WhichApplications), got {err:?}"
    );
}

#[test]
fn which_applications_malformed_entry_wrong_arity() {
    // A tuple with wrong arity (2 instead of 3).
    let reply = proper_list(vec![tuple(vec![atom_term("kernel"), charlist("desc")])]);
    let mut live = build_live(vec![reply]);
    let err = live.which_applications().expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::WhichApplications,
            ..
        }
    ));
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
    let mut live = build_live(vec![reply]);
    let pairs = live.get_all_env(atom("kernel")).expect("get_all_env");
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0].0.as_str(), "inet_dist_listen_min");
    assert!(matches!(pairs[0].1, Term::Integer(9100)));
    assert_eq!(pairs[1].0.as_str(), "error_logger");
}

#[test]
fn get_all_env_empty_for_unknown_app() {
    let reply = Term::Nil;
    let mut live = build_live(vec![reply]);
    let pairs = live.get_all_env(atom("no_such_app")).expect("get_all_env");
    assert!(pairs.is_empty());
}

#[test]
fn get_all_env_malformed_entry() {
    // An entry that is not a 2-tuple.
    let reply = proper_list(vec![atom_term("not_a_tuple")]);
    let mut live = build_live(vec![reply]);
    let err = live.get_all_env(atom("kernel")).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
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
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("no_such_app")).expect("get_all_key");
    assert!(result.is_none());
}

#[test]
fn get_all_key_ok_with_vsn() {
    let kv_list = proper_list(vec![
        tuple(vec![atom_term("vsn"), charlist("9.2")]),
        tuple(vec![atom_term("description"), binary_str("ERTS CXC")]),
    ]);
    let reply = ok_reply(kv_list);
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("kernel")).expect("get_all_key");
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
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("kernel")).expect("get_all_key");
    let keys = result.expect("should be Some");
    assert_eq!(keys.vsn.as_deref(), Some("9.2"));
    assert_eq!(keys.other.len(), 1);
    assert_eq!(keys.other[0].0.as_str(), "runtime_dependencies");
}

#[test]
fn get_all_key_modules_is_atom_list() {
    let mods = proper_list(vec![atom_term("kernel"), atom_term("application")]);
    let kv_list = proper_list(vec![tuple(vec![atom_term("modules"), mods])]);
    let reply = ok_reply(kv_list);
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("kernel")).expect("get_all_key");
    let keys = result.expect("should be Some");
    let modules = keys.modules.expect("modules should be Some");
    assert!(modules.iter().any(|a| a.as_str() == "kernel"));
}

#[test]
fn get_all_key_bad_outer_shape() {
    // Not {ok, ...} or undefined.
    let reply = proper_list(vec![atom_term("kernel")]);
    let mut live = build_live(vec![reply]);
    let err = live.get_all_key(atom("kernel")).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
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
    let mut live = build_live(vec![reply]);
    let pid = Pid::new(atom("nonode@nohost"), 0, 0, 1);
    let result = live.get_application(pid).expect("get_application");
    assert!(result.is_none());
}

#[test]
fn get_application_ok_returns_app_name() {
    let reply = ok_reply(atom_term("kernel"));
    let mut live = build_live(vec![reply]);
    let pid = Pid::new(atom("nonode@nohost"), 1, 0, 1);
    let result = live.get_application(pid).expect("get_application");
    let name = result.expect("should be Some");
    assert_eq!(name.as_str(), "kernel");
}

#[test]
fn get_application_bad_shape_is_unexpected_reply() {
    // A tuple of wrong arity.
    let reply = tuple(vec![atom_term("error"), atom_term("reason")]);
    let mut live = build_live(vec![reply]);
    let pid = Pid::new(atom("nonode@nohost"), 2, 0, 1);
    let err = live.get_application(pid).expect_err("should fail");
    // {error, reason} is a 2-tuple but first element is not 'ok'.
    assert!(
        matches!(err, AppRuntimeLiveError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn get_application_non_atom_inner_is_decode_error() {
    // {ok, 42} -- inner value is not an atom.
    let reply = ok_reply(Term::SmallInteger(42));
    let mut live = build_live(vec![reply]);
    let pid = Pid::new(atom("nonode@nohost"), 3, 0, 1);
    let err = live.get_application(pid).expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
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
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("no_such_app"), ApplicationKey::Vsn)
        .expect("get_key");
    assert!(result.is_none());
}

// ---------------------------------------------------------------------------
// get_key -- per-key value decoders
// ---------------------------------------------------------------------------

/// `{ok, Value}` wrapper. The `key` argument is documentation-only:
/// it names which key the reply belongs to at the call site for grep-
/// ability; the wire shape itself does not carry the key (the BIF
/// strips it before replying).
fn get_key_reply(_key: ApplicationKey, value: Term) -> Term {
    ok_reply(value)
}

#[test]
fn get_key_description_returns_string() {
    let reply = get_key_reply(ApplicationKey::Description, charlist("ERTS kernel"));
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::Description)
        .expect("get_key");
    let val = result.expect("should be Some");
    assert!(
        matches!(val, ApplicationKeyValue::String(ref s) if s == "ERTS kernel"),
        "got {val:?}"
    );
}

#[test]
fn get_key_description_binary_form() {
    let reply = get_key_reply(ApplicationKey::Description, binary_str("ERTS kernel"));
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::Description)
        .expect("get_key");
    assert!(matches!(
        result,
        Some(ApplicationKeyValue::String(ref s)) if s == "ERTS kernel"
    ));
}

#[test]
fn get_key_description_malformed() {
    let reply = get_key_reply(ApplicationKey::Description, Term::SmallInteger(42));
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::Description)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Description),
            ..
        }
    ));
}

#[test]
fn get_key_vsn_charlist() {
    let reply = get_key_reply(ApplicationKey::Vsn, charlist("9.2.1"));
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::Vsn)
        .expect("get_key");
    assert!(matches!(result, Some(ApplicationKeyValue::String(ref s)) if s == "9.2.1"));
}

#[test]
fn get_key_vsn_malformed() {
    let reply = get_key_reply(ApplicationKey::Vsn, Term::SmallInteger(0));
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::Vsn)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Vsn),
            ..
        }
    ));
}

#[test]
fn get_key_id_string() {
    let reply = get_key_reply(ApplicationKey::Id, binary_str("my_id"));
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::Id)
        .expect("get_key");
    assert!(matches!(result, Some(ApplicationKeyValue::String(ref s)) if s == "my_id"));
}

#[test]
fn get_key_id_malformed() {
    let reply = get_key_reply(ApplicationKey::Id, Term::Integer(42));
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::Id)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Id),
            ..
        }
    ));
}

#[test]
fn get_key_modules_atom_list() {
    let mods = proper_list(vec![atom_term("kernel"), atom_term("code")]);
    let reply = get_key_reply(ApplicationKey::Modules, mods);
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::Modules)
        .expect("get_key");
    let val = result.expect("should be Some");
    match val {
        ApplicationKeyValue::AtomList(atoms) => {
            assert_eq!(atoms.len(), 2);
            assert_eq!(atoms[0].as_str(), "kernel");
        }
        _ => panic!("expected AtomList, got {val:?}"),
    }
}

#[test]
fn get_key_modules_malformed() {
    let reply = get_key_reply(ApplicationKey::Modules, atom_term("not_a_list"));
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::Modules)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Modules),
            ..
        }
    ));
}

#[test]
fn get_key_max_p_integer() {
    let reply = get_key_reply(ApplicationKey::MaxP, Term::Integer(1000));
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::MaxP)
        .expect("get_key");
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
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::MaxP)
        .expect("get_key");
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
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::MaxP)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::MaxP),
            ..
        }
    ));
}

#[test]
fn get_key_max_t_integer() {
    let reply = get_key_reply(ApplicationKey::MaxT, Term::SmallInteger(100));
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::MaxT)
        .expect("get_key");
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
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::MaxT)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::MaxT),
            ..
        }
    ));
}

#[test]
fn get_key_max_t_infinity() {
    let reply = get_key_reply(ApplicationKey::MaxT, atom_term("infinity"));
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::MaxT)
        .expect("get_key");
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
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::Registered)
        .expect("get_key");
    match result {
        Some(ApplicationKeyValue::AtomList(atoms)) => {
            assert!(atoms.iter().any(|a| a.as_str() == "kernel_sup"));
        }
        other => panic!("expected AtomList, got {other:?}"),
    }
}

#[test]
fn get_key_registered_malformed() {
    let reply = get_key_reply(ApplicationKey::Registered, atom_term("not_a_list"));
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::Registered)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Registered),
            ..
        }
    ));
}

#[test]
fn get_key_included_applications() {
    let reply = get_key_reply(ApplicationKey::IncludedApplications, Term::Nil);
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::IncludedApplications)
        .expect("get_key");
    assert!(matches!(
        result,
        Some(ApplicationKeyValue::AtomList(ref v)) if v.is_empty()
    ));
}

#[test]
fn get_key_included_applications_malformed() {
    let reply = get_key_reply(ApplicationKey::IncludedApplications, Term::Integer(0));
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::IncludedApplications)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::IncludedApplications),
            ..
        }
    ));
}

#[test]
fn get_key_optional_applications() {
    let apps = proper_list(vec![atom_term("some_opt_app")]);
    let reply = get_key_reply(ApplicationKey::OptionalApplications, apps);
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::OptionalApplications)
        .expect("get_key");
    match result {
        Some(ApplicationKeyValue::AtomList(atoms)) => {
            assert_eq!(atoms[0].as_str(), "some_opt_app");
        }
        other => panic!("expected AtomList, got {other:?}"),
    }
}

#[test]
fn get_key_optional_applications_malformed() {
    let reply = get_key_reply(ApplicationKey::OptionalApplications, atom_term("garbage"));
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::OptionalApplications)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::OptionalApplications),
            ..
        }
    ));
}

#[test]
fn get_key_applications_atom_list() {
    let apps = proper_list(vec![atom_term("erts")]);
    let reply = get_key_reply(ApplicationKey::Applications, apps);
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::Applications)
        .expect("get_key");
    match result {
        Some(ApplicationKeyValue::AtomList(atoms)) => {
            assert_eq!(atoms[0].as_str(), "erts");
        }
        other => panic!("expected AtomList, got {other:?}"),
    }
}

#[test]
fn get_key_applications_malformed() {
    let reply = get_key_reply(ApplicationKey::Applications, Term::Integer(123));
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::Applications)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::Applications),
            ..
        }
    ));
}

#[test]
fn get_key_env_proplist() {
    let pairs = proper_list(vec![tuple(vec![atom_term("port"), Term::Integer(8080)])]);
    let reply = get_key_reply(ApplicationKey::Env, pairs);
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("myapp"), ApplicationKey::Env)
        .expect("get_key");
    match result {
        Some(ApplicationKeyValue::Env(kvs)) => {
            assert_eq!(kvs.len(), 1);
            assert_eq!(kvs[0].0.as_str(), "port");
        }
        other => panic!("expected Env, got {other:?}"),
    }
}

#[test]
fn get_key_env_malformed() {
    let reply = get_key_reply(ApplicationKey::Env, atom_term("not_a_list"));
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("myapp"), ApplicationKey::Env)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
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
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("stdlib"), ApplicationKey::Mod)
        .expect("get_key");
    assert!(
        matches!(result, Some(ApplicationKeyValue::Mod(None))),
        "expected Mod(None) for library, got {result:?}"
    );
}

#[test]
fn get_key_mod_with_callback() {
    let args = proper_list(vec![]);
    let reply = get_key_reply(ApplicationKey::Mod, tuple(vec![atom_term("kernel"), args]));
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::Mod)
        .expect("get_key");
    match result {
        Some(ApplicationKeyValue::Mod(Some(ModCallback { module, args }))) => {
            assert_eq!(module.as_str(), "kernel");
            assert!(args.is_empty());
        }
        other => panic!("expected Mod(Some(ModCallback)), got {other:?}"),
    }
}

#[test]
fn get_key_mod_with_args() {
    let args = proper_list(vec![Term::SmallInteger(42)]);
    let reply = get_key_reply(ApplicationKey::Mod, tuple(vec![atom_term("mymod"), args]));
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("myapp"), ApplicationKey::Mod)
        .expect("get_key");
    match result {
        Some(ApplicationKeyValue::Mod(Some(ModCallback { module, args }))) => {
            assert_eq!(module.as_str(), "mymod");
            assert_eq!(args.len(), 1);
        }
        other => panic!("expected Mod(Some(ModCallback)), got {other:?}"),
    }
}

#[test]
fn get_key_mod_malformed() {
    // A random atom -- not [] or {atom, list}.
    let reply = get_key_reply(ApplicationKey::Mod, atom_term("garbage"));
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::Mod)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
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
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::StartPhases)
        .expect("get_key");
    assert!(
        matches!(result, Some(ApplicationKeyValue::StartPhases(None))),
        "expected StartPhases(None), got {result:?}"
    );
}

#[test]
fn get_key_start_phases_list() {
    let phase_args = proper_list(vec![]);
    let phases = proper_list(vec![tuple(vec![atom_term("init"), phase_args])]);
    let reply = get_key_reply(ApplicationKey::StartPhases, phases);
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::StartPhases)
        .expect("get_key");
    match result {
        Some(ApplicationKeyValue::StartPhases(Some(v))) => {
            assert_eq!(v.len(), 1);
            assert_eq!(v[0].phase.as_str(), "init");
        }
        other => panic!("expected StartPhases(Some(_)), got {other:?}"),
    }
}

#[test]
fn get_key_start_phases_malformed() {
    // A tuple is not a valid start_phases shape.
    let reply = get_key_reply(ApplicationKey::StartPhases, tuple(vec![atom_term("bad")]));
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::StartPhases)
        .expect_err("should fail");
    assert!(matches!(
        err,
        AppRuntimeLiveError::DecodeKey {
            key: ErrorKey::GetKey(ApplicationKey::StartPhases),
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// get_key bad outer shape
// ---------------------------------------------------------------------------

#[test]
fn get_key_bad_outer_tuple_is_unexpected_reply() {
    // {badrpc, something}
    let reply = tuple(vec![atom_term("badrpc"), atom_term("something")]);
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::Vsn)
        .expect_err("should fail");
    assert!(
        matches!(err, AppRuntimeLiveError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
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
    assert_eq!(TermDescription::List.to_string(), "list");
    assert_eq!(TermDescription::Pid.to_string(), "pid");
    assert_eq!(TermDescription::OtherShape.to_string(), "other term shape");
}
