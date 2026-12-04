// Round-trip property tests for the `application` RPC codec in
// `erly_inspect::app_runtime`.
//
// The codec pattern is asymmetric: encoders produce RPC *request*
// envelopes; decoders consume RPC *replies*. Coverage falls into two shapes:
//
// Encoder structural assertions (request side):
//   encode_*_call(input) -> RpcEnvelope
//       module == "application"
//       function == expected_atom
//       label == expected diagnostic label
//       args encodes input correctly
//
// Decoder round-trips (reply side, where a constructible Term exists):
//   build_term(x) -> parse_*_reply(term) -> x
//
// Covered:
//   - `encode_which_applications_call`      -- zero-arg; structural (mf + Nil args)
//   - `encode_which_applications_with_timeout_call` -- AppTimeout::Millis(u32)
//   - `encode_get_all_env_call`             -- arbitrary app atom
//   - `encode_get_key_call`                 -- app atom x all ApplicationKey variants
//   - `parse_which_applications_reply`      -- Vec<ApplicationEntry> round-trip
//   - `parse_get_all_env_reply`             -- Vec<(Atom, Term)> round-trip
//   - `parse_get_application_reply`         -- Option<Atom> round-trip

use erly_etf::Term;
use erly_symbols::{Atom, Pid};
use proptest::prelude::*;

use erly_inspect::app_runtime::{
    AppTimeout, ApplicationEntry, ApplicationKey, AppsArg, RestartType,
    encode_ensure_all_started_call, encode_get_all_env_call, encode_get_key_call,
    encode_start_with_type_call, encode_which_applications_call,
    encode_which_applications_with_timeout_call, parse_ensure_all_started_reply,
    parse_get_all_env_reply, parse_get_application_reply, parse_which_applications_reply,
};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

fn arb_atom() -> impl Strategy<Value = Atom> {
    proptest::string::string_regex("[a-z_][a-z0-9_]{0,20}")
        .expect("valid regex")
        .prop_map(|s| s.parse::<Atom>().expect("atom fits OTP cap"))
}

fn arb_pid() -> impl Strategy<Value = Pid> {
    (arb_atom(), 0u32..=0x7FFF, 0u32..=0x1FFF, 1u32..=50u32)
        .prop_map(|(node, id, serial, creation)| Pid::new(node, id, serial, creation))
}

/// All 13 ApplicationKey variants.
fn arb_application_key() -> impl Strategy<Value = ApplicationKey> {
    prop_oneof![
        Just(ApplicationKey::Description),
        Just(ApplicationKey::Vsn),
        Just(ApplicationKey::Id),
        Just(ApplicationKey::Modules),
        Just(ApplicationKey::MaxP),
        Just(ApplicationKey::MaxT),
        Just(ApplicationKey::Registered),
        Just(ApplicationKey::IncludedApplications),
        Just(ApplicationKey::OptionalApplications),
        Just(ApplicationKey::Applications),
        Just(ApplicationKey::Env),
        Just(ApplicationKey::Mod),
        Just(ApplicationKey::StartPhases),
    ]
}

/// Simple leaf Terms for env values (not a badrpc shape).
fn arb_leaf_term() -> impl Strategy<Value = Term> {
    prop_oneof![
        arb_atom().prop_map(Term::Atom),
        any::<u8>().prop_map(Term::SmallInteger),
        any::<i32>().prop_map(Term::Integer),
        prop::collection::vec(any::<u8>(), 0..=8usize).prop_map(Term::Binary),
    ]
}

/// Build a `which_applications` / `loaded_applications` list term.
///
/// OTP sends `Description` and `Vsn` as either charlists or binaries;
/// the description uses the charlist carrier here so the property
/// exercises both decodes (version stays binary).
fn build_which_applications_term(entries: &[ApplicationEntry]) -> Term {
    if entries.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = entries
        .iter()
        .map(|e| {
            Term::Tuple(vec![
                Term::Atom(e.name.clone()),
                charlist_term(&e.description),
                Term::Binary(e.version.as_bytes().to_vec()),
            ])
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

/// An ASCII string as the charlist carrier (`string()`).
fn charlist_term(s: &str) -> Term {
    Term::List {
        elements: s.bytes().map(Term::SmallInteger).collect(),
        tail: Box::new(Term::Nil),
    }
}

/// Build a `get_all_env` proplist reply.
fn build_get_all_env_term(pairs: &[(Atom, Term)]) -> Term {
    if pairs.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = pairs
        .iter()
        .map(|(k, v)| Term::Tuple(vec![Term::Atom(k.clone()), v.clone()]))
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

/// Build a `get_application` reply: `{ok, AppName}` or `undefined`.
fn build_get_application_term(app: &Option<Atom>) -> Term {
    match app {
        Some(a) => Term::Tuple(vec![atom_term("ok"), Term::Atom(a.clone())]),
        None => atom_term("undefined"),
    }
}

/// Build an `ensure_all_started` success reply: `{ok, Started}`.
fn build_ensure_all_started_term(started: &[Atom]) -> Term {
    let list = if started.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: started.iter().cloned().map(Term::Atom).collect(),
            tail: Box::new(Term::Nil),
        }
    };
    Term::Tuple(vec![atom_term("ok"), list])
}

fn arb_restart_type() -> impl Strategy<Value = RestartType> {
    prop_oneof![
        Just(RestartType::Temporary),
        Just(RestartType::Transient),
        Just(RestartType::Permanent),
    ]
}

// ---------------------------------------------------------------------------
// Structural assertion helpers
// ---------------------------------------------------------------------------

fn assert_mf(
    env: &erly_inspect::app_runtime::RpcEnvelope,
    module: &str,
    function: &str,
    label: &str,
) {
    assert_eq!(
        env.module,
        Atom::known(module),
        "module mismatch: expected {module:?}, got {:?}",
        env.module
    );
    assert_eq!(
        env.function,
        Atom::known(function),
        "function mismatch: expected {function:?}, got {:?}",
        env.function
    );
    assert_eq!(
        env.label, label,
        "label mismatch: expected {label:?}, got {:?}",
        env.label
    );
}

fn assert_single_atom_arg(env: &erly_inspect::app_runtime::RpcEnvelope, expected: &str) {
    match &env.args {
        Term::List { elements, tail } if elements.len() == 1 => {
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(Atom::known(expected)));
        }
        other => panic!("expected single-element args list, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `encode_which_applications_call` structural check: no args ->
/// module=application, function=which_applications,
/// label=application:which_applications, args=Nil. A deterministic
/// invariant with no generated input, so a plain test.
#[test]
fn structural_which_applications_no_args() {
    let env = encode_which_applications_call();
    assert_mf(
        &env,
        "application",
        "which_applications",
        "application:which_applications",
    );
    assert_eq!(env.args, Term::Nil);
}

proptest! {

    /// `encode_which_applications_with_timeout_call` structural check:
    /// AppTimeout::Millis(n) -> args=[Integer(n)|BigInt(n)]. The
    /// deterministic `Infinity` case is covered in `encoding.rs`.
    #[test]
    fn structural_which_applications_with_timeout(millis in any::<u32>()) {
        // Finite timeout
        let env = encode_which_applications_with_timeout_call(AppTimeout::Millis(millis));
        assert_mf(&env, "application", "which_applications", "application:which_applications/1");
        let arg = match &env.args {
            Term::List { elements, tail } if elements.len() == 1 => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                &elements[0]
            }
            other => panic!("expected single-arg list, got {other:?}"),
        };
        // Reconstruct the millis value from the encoded term.
        match arg {
            Term::Integer(i) => {
                prop_assert!(*i >= 0, "finite timeout must be non-negative: {i}");
                prop_assert_eq!(i64::from(*i), i64::from(millis));
            }
            Term::BigInt(b) => {
                // Only values above i32::MAX reach this arm: a positive,
                // minimal little-endian magnitude of at most four bytes.
                prop_assert!(millis > i32::MAX as u32);
                prop_assert_eq!(b.sign, erly_etf::Sign::Positive);
                prop_assert_eq!(&b.digits[..], &millis.to_le_bytes()[..]);
            }
            other => panic!("unexpected timeout term: {other:?}"),
        }
    }

    /// `encode_get_all_env_call` structural check: arbitrary app atom ->
    /// module=application, function=get_all_env, args=[app_atom].
    #[test]
    fn structural_get_all_env(app in arb_atom()) {
        let env = encode_get_all_env_call(app.clone());
        assert_mf(&env, "application", "get_all_env", "application:get_all_env");
        assert_single_atom_arg(&env, app.as_str());
    }

    /// `encode_get_key_call` structural check: all 13 ApplicationKey
    /// variants -> module=application, function=get_key,
    /// args=[app_atom, key_atom] where key_atom is the OTP wire atom.
    ///
    /// The expected OTP wire atoms are pinned here against the OTP .app
    /// resource catalogue (lib/kernel/src/application.erl).
    #[test]
    fn structural_get_key(app in arb_atom(), key in arb_application_key()) {
        // Map key variant -> expected OTP wire atom, without calling the
        // private atom_name(). These are the same strings but checked
        // structurally via the RpcEnvelope output.
        let expected_key_atom = match key {
            ApplicationKey::Description => "description",
            ApplicationKey::Vsn => "vsn",
            ApplicationKey::Id => "id",
            ApplicationKey::Modules => "modules",
            ApplicationKey::MaxP => "maxP",
            ApplicationKey::MaxT => "maxT",
            ApplicationKey::Registered => "registered",
            ApplicationKey::IncludedApplications => "included_applications",
            ApplicationKey::OptionalApplications => "optional_applications",
            ApplicationKey::Applications => "applications",
            ApplicationKey::Env => "env",
            ApplicationKey::Mod => "mod",
            ApplicationKey::StartPhases => "start_phases",
        };
        let env = encode_get_key_call(app.clone(), key);
        assert_mf(&env, "application", "get_key", "application:get_key");
        match &env.args {
            Term::List { elements, tail } if elements.len() == 2 => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                assert_eq!(elements[0], Term::Atom(app.clone()), "app atom mismatch");
                assert_eq!(
                    elements[1],
                    Term::Atom(Atom::known(expected_key_atom)),
                    "key atom mismatch: expected {expected_key_atom:?}"
                );
            }
            other => panic!("expected two-element args, got {other:?}"),
        }
    }

    /// `parse_which_applications_reply` round-trip: arbitrary Vec<ApplicationEntry>
    /// -> build list term -> parse -> assert entries recovered.
    ///
    /// Covers the `Vec<ApplicationEntry>` decoder path; exercises arbitrary app
    /// names, descriptions, and version strings.
    #[test]
    fn roundtrip_which_applications(
        entries in prop::collection::vec(
            (arb_atom(),
             proptest::string::string_regex("[a-zA-Z0-9 _.-]{0,30}").expect("valid"),
             proptest::string::string_regex("[0-9.a-z]{0,15}").expect("valid")),
            0..=6
        )
    ) {
        let apps: Vec<ApplicationEntry> = entries
            .iter()
            .map(|(name, desc, vsn)| ApplicationEntry {
                name: name.clone(),
                description: desc.clone(),
                version: vsn.clone(),
            })
            .collect();
        let term = build_which_applications_term(&apps);
        let decoded = parse_which_applications_reply(term, "application:which_applications")
            .unwrap_or_else(|e| panic!("decode failed: {e}"));
        prop_assert_eq!(decoded.len(), apps.len());
        for (got, expected) in decoded.iter().zip(apps.iter()) {
            prop_assert_eq!(&got.name, &expected.name);
            prop_assert_eq!(&got.description, &expected.description);
            prop_assert_eq!(&got.version, &expected.version);
        }
    }

    /// `parse_get_all_env_reply` round-trip: arbitrary Vec<(Atom, Term)>
    /// -> build proplist term -> parse -> assert pairs recovered.
    ///
    /// Term values are leaf types that decode cleanly without hitting the
    /// badrpc envelope shape.
    #[test]
    fn roundtrip_get_all_env(
        pairs in prop::collection::vec((arb_atom(), arb_leaf_term()), 0..=6)
    ) {
        let term = build_get_all_env_term(&pairs);
        let decoded = parse_get_all_env_reply(term, "application:get_all_env")
            .unwrap_or_else(|e| panic!("decode failed: {e}"));
        prop_assert_eq!(decoded.len(), pairs.len());
        for (got, expected) in decoded.iter().zip(pairs.iter()) {
            prop_assert_eq!(&got.0, &expected.0);
            prop_assert_eq!(&got.1, &expected.1);
        }
    }

    /// `parse_get_application_reply` round-trip: Option<Atom> ->
    /// `{ok, AppName} | undefined` Term -> parse -> assert recovered.
    ///
    /// Covers both the `Some(Atom)` and `None` (undefined) decoder paths.
    #[test]
    fn roundtrip_get_application(
        app in prop_oneof![
            Just(None),
            arb_atom().prop_map(Some),
        ]
    ) {
        let term = build_get_application_term(&app);
        let decoded = parse_get_application_reply(term, "application:get_application")
            .unwrap_or_else(|e| panic!("decode failed for {app:?}: {e}"));
        prop_assert_eq!(decoded, app);
    }

    /// `encode_get_application_call` structural check for Pid argument:
    /// PidOrModule::Pid -> module=application, function=get_application,
    /// args=[Pid term]. The Module branch is deterministic and covered
    /// in `encoding.rs`; the Pid branch carries the generated pid.
    #[test]
    fn structural_get_application_pid(pid in arb_pid()) {
        use erly_inspect::app_runtime::{PidOrModule, encode_get_application_call};
        let env = encode_get_application_call(PidOrModule::Pid(pid.clone()));
        assert_mf(&env, "application", "get_application", "application:get_application");
        match &env.args {
            Term::List { elements, tail } if elements.len() == 1 => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                assert_eq!(elements[0], Term::Pid(pid));
            }
            other => panic!("expected single-arg list, got {other:?}"),
        }
    }

    /// `encode_start_with_type_call` structural check: arbitrary app atom x
    /// all `RestartType` variants -> args=[app_atom, restart_type_atom].
    #[test]
    fn structural_start_with_type(app in arb_atom(), restart_type in arb_restart_type()) {
        let expected_atom = match restart_type {
            RestartType::Temporary => "temporary",
            RestartType::Transient => "transient",
            RestartType::Permanent => "permanent",
        };
        let env = encode_start_with_type_call(app.clone(), restart_type);
        assert_mf(&env, "application", "start", "application:start/2");
        match &env.args {
            Term::List { elements, tail } if elements.len() == 2 => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                assert_eq!(elements[0], Term::Atom(app.clone()));
                assert_eq!(elements[1], Term::Atom(Atom::known(expected_atom)));
            }
            other => panic!("expected two-element args, got {other:?}"),
        }
    }

    /// `encode_ensure_all_started_call` structural check: `AppsArg::One` ->
    /// args=[bare_atom]; `AppsArg::Many` -> args=[[atom, ...]].
    #[test]
    fn structural_ensure_all_started_apps_arg(
        apps in prop_oneof![
            arb_atom().prop_map(AppsArg::One),
            prop::collection::vec(arb_atom(), 0..=5).prop_map(AppsArg::Many),
        ]
    ) {
        let env = encode_ensure_all_started_call(apps.clone());
        assert_mf(&env, "application", "ensure_all_started", "application:ensure_all_started");
        match &env.args {
            Term::List { elements, tail } if elements.len() == 1 => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                match &apps {
                    AppsArg::One(a) => prop_assert_eq!(&elements[0], &Term::Atom(a.clone())),
                    AppsArg::Many(names) => {
                        let expected = if names.is_empty() {
                            Term::Nil
                        } else {
                            Term::List {
                                elements: names.iter().cloned().map(Term::Atom).collect(),
                                tail: Box::new(Term::Nil),
                            }
                        };
                        prop_assert_eq!(&elements[0], &expected);
                    }
                }
            }
            other => panic!("expected single-arg list, got {other:?}"),
        }
    }

    /// `parse_ensure_all_started_reply` round-trip: arbitrary `Vec<Atom>` ->
    /// `{ok, Started}` term -> parse -> assert recovered.
    #[test]
    fn roundtrip_ensure_all_started(
        started in prop::collection::vec(arb_atom(), 0..=6)
    ) {
        let term = build_ensure_all_started_term(&started);
        let decoded = parse_ensure_all_started_reply(term, "application:ensure_all_started")
            .unwrap_or_else(|e| panic!("decode failed: {e}"));
        prop_assert_eq!(decoded, started);
    }
}
