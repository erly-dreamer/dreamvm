//! Real-fixture tests.
//!
//! Reads each committed `.app.src` file from `tests/fixtures/`, calls
//! `from_source_bytes`, and asserts expected shape properties (name, module
//! count, dependency list, presence/absence of `mod_callback` / `start_phases`).
//!
//! The `.app.src` fixtures are committed files captured from the pinned
//! OTP source tree; there is no regeneration command for them in this
//! tree.
//!
//! Per ADR 0010: view-crate oracle-inheritance criterion; no dedicated
//! oracle file. Real-fixture corpus + property round-trip + per-error
//! unit tests are the discipline.

use erly_release::app_resource::{MaxLimit, Vsn, from_source_bytes};

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("could not read fixture {name}: {e}"))
}

// ---------------------------------------------------------------------------
// kernel.app.src -- canonical, large, has mod callback
// ---------------------------------------------------------------------------

#[test]
fn kernel_parses() {
    let bytes = fixture("kernel.app.src");
    let app = from_source_bytes(&bytes).expect("kernel.app.src must parse");
    assert_eq!(app.name.as_str(), "kernel");
    assert_eq!(app.vsn, Some(Vsn::Literal("%VSN%".to_string())));
    // kernel has a large modules list.
    assert!(
        app.modules.len() > 50,
        "kernel should have many modules, got {}",
        app.modules.len()
    );
    // kernel is the root application; it has no mandatory `applications` deps.
    // kernel has a mod callback.
    assert!(
        app.mod_callback.is_some(),
        "kernel must have a mod callback"
    );
    let cb = app.mod_callback.unwrap();
    assert_eq!(cb.module.as_str(), "kernel");
    eprintln!(
        "kernel: {} modules, {} applications, mod_callback={}",
        app.modules.len(),
        app.applications.len(),
        cb.module.as_str()
    );
}

// ---------------------------------------------------------------------------
// stdlib.app.src -- library application; no mod callback
// ---------------------------------------------------------------------------

#[test]
fn stdlib_parses() {
    let bytes = fixture("stdlib.app.src");
    let app = from_source_bytes(&bytes).expect("stdlib.app.src must parse");
    assert_eq!(app.name.as_str(), "stdlib");
    assert_eq!(app.vsn, Some(Vsn::Literal("%VSN%".to_string())));
    assert!(
        app.modules.len() > 30,
        "stdlib should have many modules, got {}",
        app.modules.len()
    );
    // stdlib is a library application: no mod callback.
    assert!(
        app.mod_callback.is_none(),
        "stdlib must NOT have a mod callback (library application)"
    );
    eprintln!("stdlib: {} modules, mod_callback=None", app.modules.len());
}

// ---------------------------------------------------------------------------
// sasl.app.src -- uses start_phases
// ---------------------------------------------------------------------------

#[test]
fn sasl_parses() {
    let bytes = fixture("sasl.app.src");
    let app = from_source_bytes(&bytes).expect("sasl.app.src must parse");
    assert_eq!(app.name.as_str(), "sasl");
    // sasl has a mod callback.
    assert!(app.mod_callback.is_some(), "sasl must have a mod callback");
    // sasl has runtime_dependencies.
    assert!(
        !app.runtime_dependencies.is_empty(),
        "sasl must have runtime_dependencies"
    );
    let app_names: Vec<&str> = app.applications.iter().map(|a| a.as_str()).collect();
    assert!(app_names.contains(&"kernel"), "sasl must depend on kernel");
    assert!(app_names.contains(&"stdlib"), "sasl must depend on stdlib");
    eprintln!(
        "sasl: {} modules, {} runtime_deps",
        app.modules.len(),
        app.runtime_dependencies.len()
    );
}

// ---------------------------------------------------------------------------
// runtime_tools.app.src -- small, recent
// ---------------------------------------------------------------------------

#[test]
fn runtime_tools_parses() {
    let bytes = fixture("runtime_tools.app.src");
    let app = from_source_bytes(&bytes).expect("runtime_tools.app.src must parse");
    assert_eq!(app.name.as_str(), "runtime_tools");
    // The module list is synced with the pinned OTP's runtime_tools source
    // template; assert the intended coverage rather than a bare length.
    let modules: Vec<&str> = app.modules.iter().map(|m| m.as_str()).collect();
    assert_eq!(
        modules,
        [
            "appmon_info",
            "dbg",
            "observer_backend",
            "runtime_tools",
            "runtime_tools_sup",
            "erts_alloc_config",
            "ttb_autostart",
            "dyntrace",
            "system_information",
            "scheduler",
            "instrument",
            "versions",
            "msacc"
        ],
        "module list must match the pinned OTP runtime_tools template"
    );
    assert!(
        app.mod_callback.is_some(),
        "runtime_tools must have a mod callback"
    );
    assert!(
        !app.runtime_dependencies.is_empty(),
        "runtime_tools must have runtime_dependencies"
    );
    eprintln!(
        "runtime_tools: {} modules, {} runtime_deps",
        app.modules.len(),
        app.runtime_dependencies.len()
    );
}

// ---------------------------------------------------------------------------
// All four OTP fixtures: sanity pass
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// rebar3_style.app.src -- exercises rebar3 vsn directive shapes
// ---------------------------------------------------------------------------

#[test]
fn rebar3_cmd_vsn_parses() {
    let bytes = fixture("rebar3_cmd_vsn.app.src");
    let app = from_source_bytes(&bytes).expect("rebar3_cmd_vsn.app.src must parse");
    assert_eq!(app.name.as_str(), "my_cmd_vsn_app");
    match app.vsn {
        Some(Vsn::Cmd(ref s)) => assert_eq!(s, "git describe --tags --always"),
        ref other => panic!("expected Vsn::Cmd, got {other:?}"),
    }
    // Library application: no mod callback.
    assert!(app.mod_callback.is_none());
}

#[test]
fn rebar3_style_parses() {
    let bytes = fixture("rebar3_style.app.src");
    let app = from_source_bytes(&bytes).expect("rebar3_style.app.src must parse");
    assert_eq!(app.name.as_str(), "my_rebar3_app");
    match app.vsn {
        Some(Vsn::Vcs(ref a)) => assert_eq!(a.as_str(), "git"),
        ref other => panic!("expected Vsn::Vcs(git), got {other:?}"),
    }
    assert!(
        app.mod_callback.is_some(),
        "rebar3_style fixture has a mod callback"
    );
}

#[test]
fn all_otp_fixtures_have_vsn_placeholder() {
    for name in &[
        "kernel.app.src",
        "stdlib.app.src",
        "sasl.app.src",
        "runtime_tools.app.src",
    ] {
        let bytes = fixture(name);
        let app = from_source_bytes(&bytes).unwrap_or_else(|e| panic!("{name} must parse: {e}"));
        assert_eq!(
            app.vsn,
            Some(Vsn::Literal("%VSN%".to_string())),
            "{name} should have %VSN% placeholder"
        );
    }
}

#[test]
fn all_otp_fixtures_have_nonempty_modules() {
    for name in &[
        "kernel.app.src",
        "stdlib.app.src",
        "sasl.app.src",
        "runtime_tools.app.src",
    ] {
        let bytes = fixture(name);
        let app = from_source_bytes(&bytes).unwrap_or_else(|e| panic!("{name} must parse: {e}"));
        assert!(
            !app.modules.is_empty(),
            "{name} must have at least one module"
        );
    }
}

// ---------------------------------------------------------------------------
// full_properties.app.src -- synthetic fixture exercising all typed fields
// ---------------------------------------------------------------------------

#[test]
fn full_properties_fixture_exercises_all_typed_fields() {
    let bytes = fixture("full_properties.app.src");
    let app = from_source_bytes(&bytes).expect("full_properties.app.src must parse");

    assert_eq!(app.name.as_str(), "full_properties");
    assert_eq!(
        app.description,
        Some("Test full property coverage".to_string())
    );
    assert_eq!(app.id, Some("full-props-1.0".to_string()));
    assert_eq!(app.vsn, Some(Vsn::Literal("1.0.0".to_string())));

    let mod_names: Vec<&str> = app.modules.iter().map(|a| a.as_str()).collect();
    assert_eq!(mod_names, vec!["mod_a", "mod_b"]);

    let reg_names: Vec<&str> = app.registered.iter().map(|a| a.as_str()).collect();
    assert_eq!(reg_names, vec!["proc_a"]);

    let app_names: Vec<&str> = app.applications.iter().map(|a| a.as_str()).collect();
    assert_eq!(app_names, vec!["kernel", "stdlib"]);

    let opt_names: Vec<&str> = app
        .optional_applications
        .iter()
        .map(|a| a.as_str())
        .collect();
    assert_eq!(opt_names, vec!["mnesia"]);

    let incl_names: Vec<&str> = app
        .included_applications
        .iter()
        .map(|a| a.as_str())
        .collect();
    assert_eq!(incl_names, vec!["helper_app"]);

    assert_eq!(app.env.len(), 1);
    assert_eq!(app.env[0].0.as_str(), "key1");

    let cb = app
        .mod_callback
        .expect("full_properties must have mod callback");
    assert_eq!(cb.module.as_str(), "full_properties_app");

    let phases = app
        .start_phases
        .expect("full_properties must have start_phases");
    assert_eq!(phases.len(), 1);
    assert_eq!(phases[0].phase.as_str(), "init");

    assert_eq!(app.max_p, Some(MaxLimit::Infinity));
    assert_eq!(app.max_t, Some(MaxLimit::Limit(5000)));

    assert_eq!(app.runtime_dependencies, vec!["kernel-9.0".to_string()]);

    assert!(app.other.is_empty(), "no unrecognised properties expected");
}

#[test]
fn all_otp_fixtures_depend_on_kernel_or_are_kernel() {
    for name in &["stdlib.app.src", "sasl.app.src", "runtime_tools.app.src"] {
        let bytes = fixture(name);
        let app = from_source_bytes(&bytes).unwrap_or_else(|e| panic!("{name} must parse: {e}"));
        let app_names: Vec<&str> = app.applications.iter().map(|a| a.as_str()).collect();
        assert!(
            app_names.contains(&"kernel"),
            "{name} must depend on kernel, got: {app_names:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Guard: no unresolved OTP build-system macros in runtime_dependencies
// ---------------------------------------------------------------------------

#[test]
fn no_unresolved_otp_macros_in_runtime_dependencies() {
    // Fixtures copied from OTP source (.app.src) before `make` substitution
    // contain literal `@OTP-NNNNN@` placeholders.  Released .app files have
    // these replaced with concrete version strings.  This test ensures our
    // committed fixtures mirror the released form.
    for name in &[
        "kernel.app.src",
        "stdlib.app.src",
        "sasl.app.src",
        "runtime_tools.app.src",
    ] {
        let bytes = fixture(name);
        let app = from_source_bytes(&bytes).unwrap_or_else(|e| panic!("{name} must parse: {e}"));
        for dep in &app.runtime_dependencies {
            assert!(
                !dep.contains("@OTP-"),
                "{name}: runtime_dependency {dep:?} contains an unresolved \
                 OTP build-system macro (@OTP-NNNNN@); fixture must mirror \
                 the released .app, not the .app.src build source"
            );
        }
    }
}
