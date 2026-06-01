//! Differential oracle test for `dreamvm-application` (v0.5 B1 / Z3).
//!
//! Loads the committed oracle TOML (`tests/oracles/application_env_oracle.toml`,
//! captured against the mise-pinned OTP 28.3) and drives the REAL
//! `ApplicationController` Rust API the `application:*` BIFs wrap -- no mock --
//! asserting its get_env/set_env/get_key results match the OTP-captured shapes.
//!
//! # Why the controller, not a .beam fixture
//!
//! `application_controller`'s `ac_tab` env table is the BEAM-observable state
//! behind `application:get_env/set_env/get_key`; the BIFs (owned by B2,
//! `dreamvm-config`) are thin term-shaping wrappers over the controller
//! accessors. This oracle pins the accessor SEMANTICS against OTP:
//!   - get_env/2: present -> {ok, Val}; stored-undefined -> {ok, undefined};
//!     absent -> undefined.
//!   - get_env/3: absent -> default; present -> value.
//!   - set_env/3 then get_env/2 round-trips.
//!   - get_key vs get_env: the static `.app` keys (vsn/description/
//!     applications) live in get_key; the same atom under get_env is undefined.
//!
//! The BIF-level `{ok, Val}` / `undefined` term wrapping (the documented BIF
//! contract: `Some(Val)` -> `{ok, Val}`, `None` -> `undefined`,
//! controller.rs:508-511) is reproduced in the helpers here, so the asserted
//! terms are exactly what `application:get_env` returns at the BEAM surface.
//! The end-to-end `.beam` path (a fixture calling `application:get_env/2`) is
//! covered separately by the B1 `b1_app_driver` fixture.

use dreamvm_application::{AppKeys, ApplicationController};
use dreamvm_atom_table::AtomTable;
use dreamvm_ets::EtsRegistry;
use dreamvm_term::{Repr, Term};
use dreamvm_test_harness::parse_term_notation;
use erly_symbols::Pid as ErlPid;

// ---------------------------------------------------------------------------
// Oracle entry schema (a superset of the shared OracleEntry: this oracle keys
// on `op` + a free-text `args` description rather than positional args, since
// it drives a Rust API, not a fixture function).
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct EnvOracleEntry {
    name: String,
    op: String,
    expected_value: String,
}

#[derive(Debug, serde::Deserialize)]
struct EnvOracleFile {
    provenance: dreamvm_test_harness::OracleProvenance,
    entries: Vec<EnvOracleEntry>,
}

// ---------------------------------------------------------------------------
// Helpers: a controller seeded to mirror the oracle's OTP setup, plus the
// BIF-level term wrapping the oracle entries assert against.
// ---------------------------------------------------------------------------

const APP: &str = "myapp";

fn atom(atoms: &AtomTable, s: &str) -> Term {
    Term(Repr::Atom(atoms.intern(s).expect("atom cap")))
}

/// A controller loaded with the same `.app` keys the oracle's OTP setup used:
///   {application, myapp, [{description,"My App"}, {vsn,"1.2.3"},
///                         {applications,[kernel,stdlib]},
///                         {env,[{k1,v1},{k2,undefined}]}]}
fn seeded() -> (ApplicationController, EtsRegistry, AtomTable) {
    let atoms = AtomTable::default();
    let mut ets = EtsRegistry::new();
    let mut ctrl = ApplicationController::new(ErlPid::new(
        erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
        0,
        0,
        0,
    ));
    let keys = AppKeys {
        vsn: Some("1.2.3".into()),
        description: Some("My App".into()),
        dependencies: vec!["kernel".into(), "stdlib".into()],
        env: vec![
            (atom(&atoms, "k1"), atom(&atoms, "v1")),
            (atom(&atoms, "k2"), atom(&atoms, "undefined")),
        ],
        ..AppKeys::default()
    };
    ctrl.load(APP, keys, &mut ets, &atoms);
    (ctrl, ets, atoms)
}

/// The BIF wrapping for `application:get_env/2`: `Some(Val)` -> `{ok, Val}`,
/// `None` -> `undefined` (controller.rs:508-511).
fn wrap_get_env(opt: Option<Term>, atoms: &AtomTable) -> Term {
    match opt {
        Some(v) => Term(Repr::Tuple(vec![atom(atoms, "ok"), v])),
        None => atom(atoms, "undefined"),
    }
}

/// The BIF wrapping for `application:get_env/3`: `Some(Val)` -> `Val`,
/// `None` -> the supplied default.
fn wrap_get_env_default(opt: Option<Term>, default: Term) -> Term {
    opt.unwrap_or(default)
}

/// The BIF wrapping for `application:get_key/2`: `Some(Val)` -> `{ok, Val}`,
/// `None` -> `undefined` (controller.rs:578-581).
fn wrap_get_key(opt: Option<Term>, atoms: &AtomTable) -> Term {
    match opt {
        Some(v) => Term(Repr::Tuple(vec![atom(atoms, "ok"), v])),
        None => atom(atoms, "undefined"),
    }
}

/// Evaluate the controller operation named by an oracle entry, returning the
/// BEAM-surface term the corresponding `application:*` BIF would return.
fn eval(entry: &EnvOracleEntry) -> Term {
    let (mut ctrl, mut ets, atoms) = seeded();
    match entry.op.as_str() {
        "get_env" => {
            // The args description names the key; map each entry to its key.
            let key = key_for(&entry.name, &atoms);
            wrap_get_env(ctrl.get_env(APP, &key, &ets, &atoms), &atoms)
        }
        "get_env_default" => {
            let (key, default) = key_and_default_for(&entry.name, &atoms);
            wrap_get_env_default(ctrl.get_env(APP, &key, &ets, &atoms), default)
        }
        "set_then_get_env" => {
            let key = atom(&atoms, "k3");
            ctrl.set_env(
                APP,
                key.clone(),
                atom(&atoms, "hello"),
                false,
                &mut ets,
                &atoms,
            );
            wrap_get_env(ctrl.get_env(APP, &key, &ets, &atoms), &atoms)
        }
        "get_key" => {
            let key = static_key_for(&entry.name);
            wrap_get_key(ctrl.get_key(APP, key, &atoms), &atoms)
        }
        other => panic!("oracle entry {:?} has unknown op {other:?}", entry.name),
    }
}

/// The env key atom each get_env entry queries.
fn key_for(name: &str, atoms: &AtomTable) -> Term {
    match name {
        "get_env_present_key" => atom(atoms, "k1"),
        "get_env_stored_undefined_is_present" => atom(atoms, "k2"),
        "get_env_absent_key" => atom(atoms, "absent"),
        "get_env_of_static_key_is_undefined" => atom(atoms, "vsn"),
        other => panic!("no env key mapping for entry {other:?}"),
    }
}

/// The (key, default) pair each get_env/3 entry uses.
fn key_and_default_for(name: &str, atoms: &AtomTable) -> (Term, Term) {
    match name {
        "get_env_3_absent_returns_default" => (atom(atoms, "absent"), atom(atoms, "fallback")),
        "get_env_3_present_ignores_default" => (atom(atoms, "k1"), atom(atoms, "fallback")),
        other => panic!("no get_env/3 mapping for entry {other:?}"),
    }
}

/// The static `.app` key string each get_key entry queries.
fn static_key_for(name: &str) -> &'static str {
    match name {
        "get_key_vsn" => "vsn",
        "get_key_description" => "description",
        "get_key_applications" => "applications",
        "get_key_unknown_is_undefined" => "nonsense",
        other => panic!("no get_key mapping for entry {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// The oracle test.
// ---------------------------------------------------------------------------

#[test]
fn application_env_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/application_env_oracle.toml"
    );
    let text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("read oracle {oracle_path}: {e}"));
    let oracle: EnvOracleFile =
        toml::from_str(&text).unwrap_or_else(|e| panic!("parse oracle {oracle_path}: {e}"));

    assert_eq!(
        oracle.provenance.otp_version, "28.3",
        "oracle provenance otp_version mismatch"
    );

    for entry in &oracle.entries {
        let got = eval(entry);
        let expected = parse_term_notation(&entry.expected_value).unwrap_or_else(|e| {
            panic!(
                "oracle entry {:?} expected_value {:?} failed to parse: {e}",
                entry.name, entry.expected_value
            )
        });
        assert_eq!(
            got, expected,
            "application-env oracle mismatch on {:?}: DREAM produced {got:?}, OTP oracle is {expected:?}",
            entry.name
        );
    }

    eprintln!(
        "application_env_oracle_passes: {} entries verified against OTP {}",
        oracle.entries.len(),
        oracle.provenance.otp_version
    );
}
