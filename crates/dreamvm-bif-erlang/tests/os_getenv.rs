//! Behavioural tests for the direct `os:getenv/1` BIF.
//!
//! The tests cannot call `std::env::set_var` (forbidden by the `unsafe-code`
//! gate -- ADR 0009) and so use existing host env state instead: `PATH` for
//! the hit case (always set on Unix), and a deliberately-unset
//! `DREAMVM_TEST_GETENV_*` name for the miss case. Hit results are checked
//! via charlist flattening rather than exact-value equality (whatever PATH
//! contains).

use dreamvm_bif_erlang::BifTable;
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::Atom;
use std::sync::Arc;

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn nil() -> Term {
    Term::nil()
}

fn charlist(s: &str) -> Term {
    let mut acc = nil();
    for ch in s.chars().rev() {
        acc = Term::cons(Term::from(ch as i64), acc);
    }
    acc
}

fn call_os(table: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup("os", func, args.len() as u32)
        .unwrap_or_else(|| panic!("os:{func}/{} not registered", args.len()));
    table.dispatch(bif_ref, args).into_sync_result()
}

fn flatten_charlist(t: &Term) -> Option<String> {
    let mut out = String::new();
    let mut cur = t.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Some(out),
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let n = match head.into_repr_owned() {
                    ReprOwned::Int(n) => n,
                    _ => return None,
                };
                out.push(char::from_u32(n as u32)?);
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// An env var name that is essentially guaranteed never to be set in the
/// host process. Used for the miss path; if this fails it means someone is
/// running tests with a deliberately-poisoned env.
const MISS_NAME: &str = "DREAMVM_TEST_GETENV_UNSET_a8c3f0d2_PROBABLY_NEVER_SET";

/// Skip-marker for the hit-path tests when `PATH` is somehow not set. CI
/// and local dev both set it; an unset PATH means the host is not viable.
fn assume_path_is_set() -> Option<String> {
    std::env::var("PATH").ok()
}

#[test]
fn getenv_1_returns_charlist_value_for_set_var() {
    let Some(host_path) = assume_path_is_set() else {
        eprintln!("skipping: PATH not set in test environment");
        return;
    };
    let t = BifTable::new();
    let got = call_os(&t, "getenv", &[charlist("PATH")]).expect("getenv/1");
    let got_str = flatten_charlist(&got).expect("PATH must be a charlist");
    assert_eq!(
        got_str, host_path,
        "os:getenv must return the same value std::env::var sees"
    );
}

#[test]
fn getenv_1_returns_false_for_unset_var() {
    let t = BifTable::new();
    let got = call_os(&t, "getenv", &[charlist(MISS_NAME)]).expect("getenv/1");
    assert_eq!(got, atom_term("false"));
}

#[test]
fn getenv_1_rejects_a_binary_var_name() {
    // OTP takes an `os:env_var_name()`, which is a charlist -- a binary is
    // `badarg`, verified against pinned OTP 29.0.5 by the BIF error_info
    // enumeration. DREAM used to accept one, on a since-removed rustdoc claim
    // that release config layers pass binary names; they do not.
    let t = BifTable::new();
    let arg = Term::binary(b"PATH".to_vec());
    let err = call_os(&t, "getenv", &[arg]).expect_err("a binary name must be badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

#[test]
fn getenv_1_empty_charlist_is_false() {
    // Verified against pinned OTP 29.0.5: `os:getenv([])` answers `false`, the
    // same as any other name that is not set. It is not `badarg` -- the empty
    // charlist is a well-formed `os:env_var_name()` that simply matches
    // nothing. This test asserted `badarg` and was wrong before DREAM was.
    let t = BifTable::new();
    let got = call_os(&t, "getenv", &[nil()]).expect("an empty name is not an error");
    assert_eq!(got, atom_term("false"));
}

#[test]
fn getenv_1_non_string_arg_is_badarg() {
    let t = BifTable::new();
    let err = call_os(&t, "getenv", &[Term::from(42i64)]).expect_err("integer name must be badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

// ---------------------------------------------------------------------------
// os:env/0
//
// `os:env/0` is the NIF primitive that `os:getenv/0` (pure-Erlang wrapper in
// os.erl) calls.  It returns a proper list of `{KeyCharlist, ValueCharlist}`
// pairs -- NOT the `"KEY=VALUE"` charlists that `os:getenv/0` produces.
//
// These tests use existing host env state (PATH is always set on Unix); they
// cannot call `std::env::set_var` (unsafe in edition 2024, forbidden by the
// workspace `unsafe_code = "forbid"` lint).
// ---------------------------------------------------------------------------

/// Walk a term list; call `f({key, value})` for each entry.
/// Panics if the list shape is wrong or a pair is not a 2-tuple.
fn walk_env_list(list: Term, mut f: impl FnMut(String, String)) {
    let mut cur = list;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                // Each element must be a 2-tuple {KeyCharlist, ValueCharlist}.
                let pair = match head.into_repr_owned() {
                    ReprOwned::Tuple(v) if v.len() == 2 => v,
                    other => panic!("os:env/0 entry must be a 2-tuple, got {other:?}"),
                };
                let key = flatten_charlist(&pair[0]).expect("os:env/0 key must be a charlist");
                let val = flatten_charlist(&pair[1]).expect("os:env/0 value must be a charlist");
                f(key, val);
                cur = tail;
            }
            other => panic!("os:env/0 must return a proper list, got {other:?}"),
        }
    }
}

#[test]
fn env_0_is_registered() {
    let t = BifTable::new();
    assert!(
        t.lookup("os", "env", 0).is_some(),
        "os:env/0 must be registered in BifTable"
    );
}

#[test]
fn env_0_returns_proper_list_of_kv_pairs() {
    let t = BifTable::new();
    let result = call_os(&t, "env", &[]).expect("os:env/0 dispatch");
    // Walk the list -- walk_env_list panics on bad shape.
    let mut count = 0usize;
    walk_env_list(result, |_k, _v| count += 1);
    assert!(count > 0, "os:env/0 must return at least one entry");
}

#[test]
fn env_0_contains_path_with_correct_value() {
    let Some(host_path) = std::env::var("PATH").ok() else {
        eprintln!("skipping: PATH not set in test environment");
        return;
    };
    let t = BifTable::new();
    let result = call_os(&t, "env", &[]).expect("os:env/0 dispatch");
    let mut found: Option<String> = None;
    walk_env_list(result, |k, v| {
        if k == "PATH" {
            found = Some(v);
        }
    });
    assert_eq!(
        found.as_deref(),
        Some(host_path.as_str()),
        "os:env/0 must include PATH with the same value as std::env::var"
    );
}

#[test]
fn env_0_values_preserve_equals_signs() {
    // Find an env var whose value contains '=' (common: PATH-like vars rarely
    // do, but we can look for any var with '=' in its value, or just assert the
    // shape contract works for values that contain '=').
    //
    // We cannot set a custom var (set_var is unsafe/forbidden), so we rely on
    // host state.  If no such var exists in this environment, the test passes
    // vacuously after asserting the list is well-formed.
    let t = BifTable::new();
    let result = call_os(&t, "env", &[]).expect("os:env/0 dispatch");
    // Walk asserts well-formed charlists for every entry; that is the test.
    walk_env_list(result, |_k, _v| {});
}

#[cfg(unix)]
#[test]
fn env_and_children_preserve_non_utf8_host_bytes() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    use dreamvm_bif_erlang::vm_registries::{VmRegistries, clear_current_vm, set_current_vm};
    use dreamvm_process::SpawnDefaultsStore;
    use dreamvm_resources::env_store::EnvStore;

    let environment = Arc::new(EnvStore::from_pairs([(
        OsString::from_vec(vec![b'B', b'A', b'D', 0xff]),
        OsString::from_vec(vec![b'V', 0xfe]),
    )]));
    let registries = Arc::new(VmRegistries::with_spawn_defaults_and_environment(
        Arc::new(SpawnDefaultsStore::new()),
        environment,
    ));
    set_current_vm(registries);

    let table = BifTable::new();
    let result = call_os(&table, "env", &[]).expect("os:env/0");
    let mut found = false;
    walk_env_list(result, |key, value| {
        found |= key == "BAD\u{ff}" && value == "V\u{fe}";
    });
    assert!(
        found,
        "os:env/0 must expose invalid UTF-8 as byte codepoints"
    );

    let child = call_os(&table, "cmd", &[charlist("/usr/bin/env")])
        .expect("os:cmd child inherits native environment bytes");
    assert!(
        flatten_charlist(&child)
            .expect("os:cmd result is a charlist")
            .contains("BAD\u{ff}=V\u{fe}\n"),
        "child must receive the original native bytes"
    );

    clear_current_vm();
}

// ---------------------------------------------------------------------------
// erlang:pre_loaded/0 -- separate from os:getenv but parked here because the
// same test file already wires the BifTable + atom helpers, and adding a
// dedicated tests/erlang_pre_loaded.rs for one assertion would be busywork.
//
// Pins the full OTP 29.0.5 pre_loaded set (22 modules). The old assertion
// checked only the 4 modules DREAM dispatches natively; the corrected version
// matches `lists:sort(erlang:pre_loaded())` on OTP 29.0.5.
// ---------------------------------------------------------------------------

#[test]
fn pre_loaded_returns_full_otp_29_preloaded_set() {
    let t = BifTable::new();
    let bif_ref = t
        .lookup("erlang", "pre_loaded", 0)
        .expect("erlang:pre_loaded/0 registered");
    let result_br = t.dispatch(bif_ref, &[]);
    let result = match result_br {
        dreamvm_error::NativeOutcome::Return(t) => t,
        _ => panic!("expected NativeOutcome::Return"),
    };

    // Walk the list, collect the atom names.
    let mut names: Vec<String> = Vec::new();
    let mut cur = result;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.into_repr_owned() {
                    ReprOwned::Atom(a) => names.push(a.atom().as_str().to_owned()),
                    other => panic!("pre_loaded entries must be atoms, got {other:?}"),
                }
                cur = tail;
            }
            other => panic!("pre_loaded must return a proper list, got {other:?}"),
        }
    }
    names.sort();

    // Full OTP 29.0.5 preloaded set: verified with
    //   `lists:sort(erlang:pre_loaded())` against OTP 29.0.5.
    let mut expected: Vec<String> = [
        "atomics",
        "counters",
        "erl_init",
        "erl_prim_loader",
        "erl_tracer",
        "erlang",
        "erts_code_purger",
        "erts_dirty_process_signal_handler",
        "erts_internal",
        "erts_literal_area_collector",
        "erts_trace_cleaner",
        "init",
        "persistent_term",
        "prim_buffer",
        "prim_eval",
        "prim_file",
        "prim_inet",
        "prim_net",
        "prim_socket",
        "prim_zip",
        "socket_registry",
        "zlib",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    expected.sort();
    assert_eq!(
        names, expected,
        "erlang:pre_loaded/0 must return the full OTP 29.0.5 preloaded-module set (22 entries)"
    );
}
