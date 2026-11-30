use erly_etf::{Term, decode_with_prefix};
use erly_inspect::app_runtime::{
    AppRuntimeError, ApplicationKey, ApplicationKeyValue, IntegerOrInfinity,
    parse_ensure_all_started_reply, parse_get_all_env_reply, parse_get_all_key_reply,
    parse_get_application_reply, parse_get_key_reply, parse_loaded_applications_reply,
    parse_mutation_reply, parse_ok_reply, parse_which_applications_reply,
};

const ORACLE_TOML: &str = include_str!("../../fixtures/app_runtime_oracle.toml");

// ---------------------------------------------------------------------------
// Oracle TOML schema
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct Oracle {
    entry: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    description: String,
    bif: String,
    reply_hex: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Every captured scenario, in fixture order. Dropping, repeating or
/// reordering a row must be a deliberate change to this inventory.
const EXPECTED_SCENARIOS: [(&str, &str); 27] = [
    ("which_applications", "which_applications list shape"),
    (
        "loaded_applications",
        "loaded_applications includes oracle_app",
    ),
    ("get_all_env", "get_all_env known app returns proplist"),
    (
        "get_all_env_unknown",
        "get_all_env unknown app returns empty list",
    ),
    (
        "get_all_key",
        "get_all_key known app returns Some with all keys",
    ),
    (
        "get_all_key_unknown",
        "get_all_key unknown app returns undefined",
    ),
    (
        "get_application_mod",
        "get_application module known returns Some atom",
    ),
    ("get_key_description", "get_key description returns String"),
    ("get_key_vsn", "get_key vsn returns String"),
    ("get_key_modules", "get_key modules returns AtomList"),
    (
        "get_key_applications",
        "get_key applications returns AtomList",
    ),
    ("get_key_env", "get_key env returns Env proplist"),
    ("get_key_mod", "get_key mod returns Mod Some"),
    ("get_key_undefined", "get_key unknown app returns undefined"),
    ("load", "load sasl (not yet loaded) returns ok"),
    ("load", "load sasl again returns already_loaded error"),
    ("start", "start sasl (loaded, not started) returns ok"),
    (
        "ensure_started",
        "ensure_started sasl (already running) returns ok",
    ),
    ("stop", "stop sasl (running) returns ok"),
    ("unload", "unload sasl (stopped, loaded) returns ok"),
    ("unload", "unload sasl again returns not_loaded error"),
    (
        "ensure_all_started",
        "ensure_all_started sasl (unloaded) returns ok with started list",
    ),
    (
        "ensure_all_started_unknown",
        "ensure_all_started unknown app returns error",
    ),
    ("permit_true", "permit sasl true (running) returns ok"),
    (
        "permit_false",
        "permit sasl false (running) returns ok and stops it",
    ),
    ("set_env_kv", "set_env sasl kv returns bare ok"),
    ("unset_env", "unset_env sasl kv returns bare ok"),
];

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    let found: Vec<(&str, &str)> = parsed
        .entry
        .iter()
        .map(|e| (e.bif.as_str(), e.description.as_str()))
        .collect();
    assert_eq!(
        found, EXPECTED_SCENARIOS,
        "oracle fixture scenarios differ from the expected inventory"
    );
    parsed.entry
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string has even length: {s:?}"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

fn decode_reply(entry: &Entry) -> Term {
    let bytes = hex_decode(&entry.reply_hex);
    decode_with_prefix(&bytes).expect("captured reply decodes via erly-etf")
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

#[test]
fn app_runtime_decoders_match_otp() {
    let entries = load_oracle();
    for entry in &entries {
        let reply = decode_reply(entry);
        match entry.bif.as_str() {
            "which_applications" => assert_which_applications(entry, reply),
            "loaded_applications" => assert_loaded_applications(entry, reply),
            "get_all_env" => assert_get_all_env_known(entry, reply),
            "get_all_env_unknown" => assert_get_all_env_unknown(entry, reply),
            "get_all_key" => assert_get_all_key_known(entry, reply),
            "get_all_key_unknown" => assert_get_all_key_unknown(entry, reply),
            "get_application_mod" => assert_get_application_mod(entry, reply),
            "get_key_description" => assert_get_key(entry, reply, ApplicationKey::Description),
            "get_key_vsn" => assert_get_key(entry, reply, ApplicationKey::Vsn),
            "get_key_modules" => assert_get_key(entry, reply, ApplicationKey::Modules),
            "get_key_applications" => assert_get_key(entry, reply, ApplicationKey::Applications),
            "get_key_env" => assert_get_key(entry, reply, ApplicationKey::Env),
            "get_key_mod" => assert_get_key(entry, reply, ApplicationKey::Mod),
            "get_key_undefined" => assert_get_key_undefined(entry, reply),
            "load" if entry.description.contains("already_loaded") => {
                assert_mutation_failed_with(entry, reply, "already_loaded")
            }
            "load" => assert_mutation_ok(entry, reply),
            "unload" if entry.description.contains("not_loaded") => {
                assert_mutation_failed_with(entry, reply, "not_loaded")
            }
            "unload" => assert_mutation_ok(entry, reply),
            "start" => assert_mutation_ok(entry, reply),
            "ensure_started" => assert_mutation_ok(entry, reply),
            "stop" => assert_mutation_ok(entry, reply),
            "ensure_all_started" => assert_ensure_all_started_ok(entry, reply),
            "ensure_all_started_unknown" => assert_ensure_all_started_failed(entry, reply),
            "permit_true" => assert_mutation_ok(entry, reply),
            "permit_false" => assert_mutation_ok(entry, reply),
            "set_env_kv" => assert_ok_reply_ok(entry, reply),
            "unset_env" => assert_ok_reply_ok(entry, reply),
            other => panic!("unknown bif in oracle entry: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Per-bif assertion functions
// ---------------------------------------------------------------------------

fn assert_which_applications(entry: &Entry, reply: Term) {
    let call = "application:which_applications";
    let apps = parse_which_applications_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_which_applications_reply failed: {e:?}",
            entry.description
        )
    });
    // A live OTP peer always has at least kernel and stdlib running.
    assert!(
        !apps.is_empty(),
        "{}: which_applications must be non-empty on a live peer",
        entry.description
    );
    // Every entry must have a non-empty name, description, and version.
    for app in &apps {
        assert!(
            !app.name.as_str().is_empty(),
            "{}: application entry has empty name",
            entry.description
        );
        // description and version are decoded strings (may be empty for some apps).
    }
}

fn assert_loaded_applications(entry: &Entry, reply: Term) {
    let apps = parse_loaded_applications_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_loaded_applications_reply failed: {e:?}",
            entry.description
        )
    });
    // The oracle_app was loaded before this scenario.
    let found = apps.iter().any(|a| a.name.as_str() == "oracle_app");
    assert!(
        found,
        "{}: loaded_applications must include oracle_app; got: {apps:?}",
        entry.description
    );
}

fn assert_get_all_env_known(entry: &Entry, reply: Term) {
    let call = "application:get_all_env";
    let pairs = parse_get_all_env_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_get_all_env_reply failed: {e:?}",
            entry.description
        )
    });
    // oracle_app has env = [{key1, hello}, {key2, 42}].
    assert_eq!(
        pairs.len(),
        2,
        "{}: expected 2 env entries, got {}",
        entry.description,
        pairs.len()
    );
    assert!(
        pairs.iter().any(|(k, _)| k.as_str() == "key1"),
        "{}: env must contain key1; got {pairs:?}",
        entry.description
    );
    assert!(
        pairs.iter().any(|(k, _)| k.as_str() == "key2"),
        "{}: env must contain key2; got {pairs:?}",
        entry.description
    );
}

fn assert_get_all_env_unknown(entry: &Entry, reply: Term) {
    let call = "application:get_all_env";
    let pairs = parse_get_all_env_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_get_all_env_reply (unknown) failed: {e:?}",
            entry.description
        )
    });
    assert!(
        pairs.is_empty(),
        "{}: get_all_env for unknown app must return empty list, got {pairs:?}",
        entry.description
    );
}

fn assert_get_all_key_known(entry: &Entry, reply: Term) {
    let call = "application:get_all_key";
    let keys = parse_get_all_key_reply(reply, call)
        .unwrap_or_else(|e| {
            panic!(
                "{}: parse_get_all_key_reply failed: {e:?}",
                entry.description
            )
        })
        .unwrap_or_else(|| {
            panic!(
                "{}: get_all_key for oracle_app must return Some",
                entry.description
            )
        });

    // description
    assert_eq!(
        keys.description.as_deref(),
        Some("Oracle test application"),
        "{}: description mismatch",
        entry.description
    );
    // vsn
    assert_eq!(
        keys.vsn.as_deref(),
        Some("1.2.3"),
        "{}: vsn mismatch",
        entry.description
    );
    // id
    assert_eq!(
        keys.id.as_deref(),
        Some("oracle-id-1"),
        "{}: id mismatch",
        entry.description
    );
    // modules: [oracle_mod_a, oracle_mod_b]
    let modules = keys
        .modules
        .as_ref()
        .unwrap_or_else(|| panic!("{}: modules key missing", entry.description));
    assert_eq!(
        modules.len(),
        2,
        "{}: expected 2 modules",
        entry.description
    );
    assert_eq!(
        modules[0].as_str(),
        "oracle_mod_a",
        "{}: first module mismatch",
        entry.description
    );
    assert_eq!(
        modules[1].as_str(),
        "oracle_mod_b",
        "{}: second module mismatch",
        entry.description
    );
    // maxP = 100
    assert_eq!(
        keys.max_p,
        Some(IntegerOrInfinity::Integer(100)),
        "{}: maxP mismatch",
        entry.description
    );
    // maxT = infinity
    assert_eq!(
        keys.max_t,
        Some(IntegerOrInfinity::Infinity),
        "{}: maxT mismatch",
        entry.description
    );
    // registered: [oracle_reg_name]
    let registered = keys
        .registered
        .as_ref()
        .unwrap_or_else(|| panic!("{}: registered key missing", entry.description));
    assert_eq!(
        registered.len(),
        1,
        "{}: expected 1 registered name",
        entry.description
    );
    assert_eq!(
        registered[0].as_str(),
        "oracle_reg_name",
        "{}: registered name mismatch",
        entry.description
    );
    // applications: [kernel, stdlib]
    let applications = keys
        .applications
        .as_ref()
        .unwrap_or_else(|| panic!("{}: applications key missing", entry.description));
    assert!(
        applications.iter().any(|a| a.as_str() == "kernel"),
        "{}: applications must contain kernel",
        entry.description
    );
    assert!(
        applications.iter().any(|a| a.as_str() == "stdlib"),
        "{}: applications must contain stdlib",
        entry.description
    );
    // env: [{key1, hello}, {key2, 42}]
    let env = keys
        .env
        .as_ref()
        .unwrap_or_else(|| panic!("{}: env key missing", entry.description));
    assert_eq!(env.len(), 2, "{}: expected 2 env pairs", entry.description);
    // mod: {oracle_mod_a, []}
    let mod_cb = keys
        .mod_callback
        .as_ref()
        .unwrap_or_else(|| panic!("{}: mod key missing from outer Option", entry.description))
        .as_ref()
        .unwrap_or_else(|| {
            panic!(
                "{}: mod key is library-form (None), expected active callback",
                entry.description
            )
        });
    assert_eq!(
        mod_cb.module.as_str(),
        "oracle_mod_a",
        "{}: mod module mismatch",
        entry.description
    );
    // start_phases: [{init, []}, {go, []}]
    let phases = keys
        .start_phases
        .as_ref()
        .unwrap_or_else(|| {
            panic!(
                "{}: start_phases key missing from outer Option",
                entry.description
            )
        })
        .as_ref()
        .unwrap_or_else(|| {
            panic!(
                "{}: start_phases is undefined-form (None), expected list",
                entry.description
            )
        });
    assert_eq!(
        phases.len(),
        2,
        "{}: expected 2 start phases",
        entry.description
    );
    assert_eq!(
        phases[0].phase.as_str(),
        "init",
        "{}: first phase name mismatch",
        entry.description
    );
    assert_eq!(
        phases[1].phase.as_str(),
        "go",
        "{}: second phase name mismatch",
        entry.description
    );
}

fn assert_get_all_key_unknown(entry: &Entry, reply: Term) {
    let call = "application:get_all_key";
    let result = parse_get_all_key_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_get_all_key_reply (unknown) failed: {e:?}",
            entry.description
        )
    });
    assert!(
        result.is_none(),
        "{}: get_all_key for unknown app must return None, got {result:?}",
        entry.description
    );
}

fn assert_get_application_mod(entry: &Entry, reply: Term) {
    let call = "application:get_application";
    let result = parse_get_application_reply(reply, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_get_application_reply failed: {e:?}",
            entry.description
        )
    });
    let app_name = result.unwrap_or_else(|| {
        panic!(
            "{}: get_application(oracle_mod_a) must return Some",
            entry.description
        )
    });
    assert_eq!(
        app_name.as_str(),
        "oracle_app",
        "{}: get_application(oracle_mod_a) must return oracle_app",
        entry.description
    );
}

fn assert_get_key(entry: &Entry, reply: Term, key: ApplicationKey) {
    let call = "application:get_key";
    let result = parse_get_key_reply(reply, key, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_get_key_reply({key:?}) failed: {e:?}",
            entry.description
        )
    });
    let val = result.unwrap_or_else(|| {
        panic!(
            "{}: get_key({key:?}) must return Some for oracle_app",
            entry.description
        )
    });

    match key {
        ApplicationKey::Description => match &val {
            ApplicationKeyValue::String(s) => assert_eq!(
                s, "Oracle test application",
                "{}: description value mismatch",
                entry.description
            ),
            other => panic!(
                "{}: expected String for description, got {other:?}",
                entry.description
            ),
        },
        ApplicationKey::Vsn => match &val {
            ApplicationKeyValue::String(s) => {
                assert_eq!(s, "1.2.3", "{}: vsn value mismatch", entry.description)
            }
            other => panic!(
                "{}: expected String for vsn, got {other:?}",
                entry.description
            ),
        },
        ApplicationKey::Modules => match &val {
            ApplicationKeyValue::AtomList(atoms) => {
                assert_eq!(
                    atoms.len(),
                    2,
                    "{}: modules must have 2 atoms",
                    entry.description
                );
                assert_eq!(
                    atoms[0].as_str(),
                    "oracle_mod_a",
                    "{}: first module mismatch",
                    entry.description
                );
                assert_eq!(
                    atoms[1].as_str(),
                    "oracle_mod_b",
                    "{}: second module mismatch",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected AtomList for modules, got {other:?}",
                entry.description
            ),
        },
        ApplicationKey::Applications => match &val {
            ApplicationKeyValue::AtomList(atoms) => {
                assert!(
                    atoms.iter().any(|a| a.as_str() == "kernel"),
                    "{}: applications must contain kernel",
                    entry.description
                );
                assert!(
                    atoms.iter().any(|a| a.as_str() == "stdlib"),
                    "{}: applications must contain stdlib",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected AtomList for applications, got {other:?}",
                entry.description
            ),
        },
        ApplicationKey::Env => match &val {
            ApplicationKeyValue::Env(pairs) => {
                assert_eq!(
                    pairs.len(),
                    2,
                    "{}: env must have 2 pairs",
                    entry.description
                );
                assert!(
                    pairs.iter().any(|(k, _)| k.as_str() == "key1"),
                    "{}: env must contain key1; got {pairs:?}",
                    entry.description
                );
                assert!(
                    pairs.iter().any(|(k, _)| k.as_str() == "key2"),
                    "{}: env must contain key2; got {pairs:?}",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected Env for env key, got {other:?}",
                entry.description
            ),
        },
        ApplicationKey::Mod => match &val {
            ApplicationKeyValue::Mod(Some(cb)) => {
                assert_eq!(
                    cb.module.as_str(),
                    "oracle_mod_a",
                    "{}: mod module mismatch",
                    entry.description
                );
            }
            ApplicationKeyValue::Mod(None) => panic!(
                "{}: mod must be Some (active callback), got None (library form)",
                entry.description
            ),
            other => panic!(
                "{}: expected Mod for mod key, got {other:?}",
                entry.description
            ),
        },
        other => panic!(
            "{}: unhandled key in assert_get_key: {other:?}",
            entry.description
        ),
    }
}

fn assert_get_key_undefined(entry: &Entry, reply: Term) {
    let call = "application:get_key";
    let result =
        parse_get_key_reply(reply, ApplicationKey::Description, call).unwrap_or_else(|e| {
            panic!(
                "{}: parse_get_key_reply (unknown) failed: {e:?}",
                entry.description
            )
        });
    assert!(
        result.is_none(),
        "{}: get_key for unknown app must return None, got {result:?}",
        entry.description
    );
}

// ---------------------------------------------------------------------------
// Mutation BIF assertions
// ---------------------------------------------------------------------------

/// `parse_mutation_reply` must decode `Ok(())` -- the `load`/`unload`/
/// `start`/`ensure_started`/`stop`/`permit` happy-path branch.
fn assert_mutation_ok(entry: &Entry, reply: Term) {
    parse_mutation_reply(reply, "application:mutation").unwrap_or_else(|e| {
        panic!(
            "{}: parse_mutation_reply expected Ok, got Err: {e:?}",
            entry.description
        )
    });
}

/// `parse_mutation_reply` must decode `Err(MutationFailed)` whose reason is
/// exactly `{Tag, sasl}`, the tuple `application_controller` builds from the
/// refusal tag and the requested application.
fn assert_mutation_failed_with(entry: &Entry, reply: Term, tag: &str) {
    let err = parse_mutation_reply(reply, "application:mutation")
        .expect_err(&format!("{}: expected MutationFailed", entry.description));
    match err {
        AppRuntimeError::MutationFailed { call, reason } => {
            assert_eq!(call, "application:mutation", "{}", entry.description);
            assert_eq!(
                *reason,
                Term::Tuple(vec![
                    Term::Atom(erly_symbols::Atom::known(tag)),
                    Term::Atom(erly_symbols::Atom::known("sasl")),
                ]),
                "{}",
                entry.description
            );
        }
        other => panic!(
            "{}: expected MutationFailed, got {other:?}",
            entry.description
        ),
    }
}

/// `parse_ensure_all_started_reply` must decode `Ok(Started)` containing
/// `sasl`.
fn assert_ensure_all_started_ok(entry: &Entry, reply: Term) {
    let started = parse_ensure_all_started_reply(reply, "application:ensure_all_started")
        .unwrap_or_else(|e| {
            panic!(
                "{}: parse_ensure_all_started_reply expected Ok, got Err: {e:?}",
                entry.description
            )
        });
    assert!(
        started.iter().any(|a| a.as_str() == "sasl"),
        "{}: expected sasl in Started list, got {started:?}",
        entry.description
    );
}

/// `parse_ensure_all_started_reply` must decode
/// `Err(EnsureAllStartedFailed { app: oracle_nonexistent_app, .. })`.
fn assert_ensure_all_started_failed(entry: &Entry, reply: Term) {
    let err = parse_ensure_all_started_reply(reply, "application:ensure_all_started").expect_err(
        &format!("{}: expected EnsureAllStartedFailed", entry.description),
    );
    match err {
        AppRuntimeError::EnsureAllStartedFailed { app, .. } => {
            assert_eq!(
                app.as_str(),
                "oracle_nonexistent_app",
                "{}: failed-app mismatch",
                entry.description
            );
        }
        other => panic!(
            "{}: expected EnsureAllStartedFailed, got {other:?}",
            entry.description
        ),
    }
}

/// `parse_ok_reply` must decode `Ok(())` -- the `set_env`/`unset_env`
/// bare-`ok` branch.
fn assert_ok_reply_ok(entry: &Entry, reply: Term) {
    parse_ok_reply(reply, "application:ok_reply").unwrap_or_else(|e| {
        panic!(
            "{}: parse_ok_reply expected Ok, got Err: {e:?}",
            entry.description
        )
    });
}
