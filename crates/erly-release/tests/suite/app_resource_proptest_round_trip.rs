//! Round-trip property tests.
//!
//! Property: `from_source_bytes(&render(&app)) == Ok(app)` for
//! proptest-generated `App` values.
//!
//! Also verifies that each OTP fixture round-trips through the render/parse
//! cycle: `from_source_bytes(&render(&from_source_bytes(bytes)?)) ==
//! from_source_bytes(bytes)`.
//!
//! Per ADR 0010: view-crate oracle-inheritance criterion; round-trip
//! property tests are the load-bearing coverage complement.

use erly_etf::Term;
use erly_release::app_resource::{
    App, MaxLimit, ModCallback, StartPhase, Vsn, from_source_bytes, render,
};
use erly_symbols::Atom;
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Atom strategy: valid bare Erlang atom names
// ---------------------------------------------------------------------------

fn arb_atom_name() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_]{0,8}"
}

fn arb_atom() -> impl Strategy<Value = Atom> {
    arb_atom_name().prop_map(|s| Atom::from_utf8(s.as_bytes()).unwrap())
}

fn arb_atom_vec() -> impl Strategy<Value = Vec<Atom>> {
    prop::collection::vec(arb_atom(), 0..=4)
}

// ---------------------------------------------------------------------------
// Term strategy: simple terms that render and parse cleanly
// ---------------------------------------------------------------------------

fn arb_simple_term() -> impl Strategy<Value = Term> {
    prop_oneof![
        arb_atom().prop_map(Term::Atom),
        (0u8..=127u8).prop_map(Term::SmallInteger),
        Just(Term::Nil),
    ]
}

fn arb_max_limit() -> impl Strategy<Value = MaxLimit> {
    prop_oneof![
        Just(MaxLimit::Infinity),
        (1u64..=1_000_000u64).prop_map(MaxLimit::Limit),
    ]
}

// ---------------------------------------------------------------------------
// String strategy: printable ASCII, no double-quote (avoids escaping edge cases)
// ---------------------------------------------------------------------------

fn arb_version_string() -> impl Strategy<Value = String> {
    "[0-9]{1,3}\\.[0-9]{1,3}"
}

fn arb_vsn() -> impl Strategy<Value = Vsn> {
    prop_oneof![
        arb_version_string().prop_map(Vsn::Literal),
        arb_atom().prop_map(Vsn::Vcs),
        "[a-zA-Z0-9 _.-]{1,20}".prop_map(Vsn::Cmd),
        "[a-zA-Z0-9_./-]{1,20}".prop_map(Vsn::File),
        // `cmd` and `file` are the reserved directive heads: the parser
        // reads `{cmd, _}` / `{file, _}` as the typed string forms, so a
        // generated VcsTagged carrying one would not round-trip. Types
        // doc for Vsn::VcsTagged states the same exclusion.
        (arb_atom(), arb_atom())
            .prop_filter("reserved vcs directive head", |(vcs, _)| {
                vcs.as_str() != "cmd" && vcs.as_str() != "file"
            })
            .prop_map(|(vcs, args_atom)| Vsn::VcsTagged {
                vcs,
                args: Term::Atom(args_atom),
            }),
    ]
}

fn arb_description() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9 _-]{1,30}"
}

// ---------------------------------------------------------------------------
// Runtime-dependency string strategy: "<atom-name>-<version>"
// ---------------------------------------------------------------------------

fn arb_runtime_dep_string() -> impl Strategy<Value = String> {
    // Format: <name>-<major>.<minor> or <name>-<major>.<minor>.<patch>
    prop_oneof![
        "[a-z]{1,8}-[0-9]{1,2}\\.[0-9]{1,2}",
        "[a-z]{1,8}-[0-9]{1,2}\\.[0-9]{1,2}\\.[0-9]{1,2}",
    ]
}

// ---------------------------------------------------------------------------
// other entry strategy: (Atom, simple Term).
//
// `other` is the open-shape passthrough for keys the parser does
// not recognise. Generating a reserved key here breaks the
// round-trip property: the renderer emits `{reserved_key, val}`
// the same way it would for the corresponding typed field, and
// the re-parser routes it back to that field instead of `other`.
// Filter the reserved set out of the strategy.
const RESERVED_OTHER_KEYS: &[&str] = &[
    "description",
    "id",
    "vsn",
    "modules",
    "registered",
    "applications",
    "optional_applications",
    "env",
    "mod",
    "start_phases",
    "included_applications",
    "maxP",
    "maxT",
    "runtime_dependencies",
];

fn arb_other_entry() -> impl Strategy<Value = (Atom, Term)> {
    (arb_atom(), arb_simple_term()).prop_filter(
        "`other` keys must not collide with recognised App properties",
        |(k, _)| !RESERVED_OTHER_KEYS.contains(&k.as_str()),
    )
}

// ---------------------------------------------------------------------------
// ModCallback strategy
// ---------------------------------------------------------------------------

fn arb_mod_callback() -> impl Strategy<Value = Option<ModCallback>> {
    prop_oneof![
        Just(None),
        (arb_atom(), arb_simple_term())
            .prop_map(|(module, args)| { Some(ModCallback { module, args }) }),
    ]
}

// ---------------------------------------------------------------------------
// StartPhase strategy
// ---------------------------------------------------------------------------

fn arb_start_phase() -> impl Strategy<Value = StartPhase> {
    (arb_atom(), arb_simple_term()).prop_map(|(phase, args)| StartPhase { phase, args })
}

fn arb_start_phases() -> impl Strategy<Value = Option<Vec<StartPhase>>> {
    prop_oneof![
        Just(None),
        prop::collection::vec(arb_start_phase(), 0..=3).prop_map(Some),
    ]
}

// ---------------------------------------------------------------------------
// Env proplist strategy
// ---------------------------------------------------------------------------

fn arb_env() -> impl Strategy<Value = Vec<(Atom, Term)>> {
    // The parser rejects duplicate environment parameter names, as OTP's
    // application_controller does at load admission, so the generator
    // must not produce them: dedupe by key, keeping first occurrences.
    prop::collection::vec((arb_atom(), arb_simple_term()), 0..=3).prop_map(|pairs| {
        let mut seen = std::collections::HashSet::new();
        pairs
            .into_iter()
            .filter(|(key, _)| seen.insert(key.clone()))
            .collect()
    })
}

// ---------------------------------------------------------------------------
// App strategy
// ---------------------------------------------------------------------------

fn arb_app() -> impl Strategy<Value = App> {
    // proptest's Strategy impl for tuples tops out at 12 elements.
    // Split into three sub-tuples and combine.
    let base = (
        arb_atom(),
        prop_oneof![Just(None), arb_description().prop_map(Some)],
        prop_oneof![Just(None), "[a-zA-Z0-9._-]{1,20}".prop_map(Some)],
        prop_oneof![Just(None), arb_vsn().prop_map(Some)],
        arb_atom_vec(),
        arb_atom_vec(),
        arb_atom_vec(),
        arb_atom_vec(),
        arb_env(),
        arb_mod_callback(),
    );
    let mid = (
        arb_start_phases(),
        arb_atom_vec(),
        prop_oneof![Just(None), arb_max_limit().prop_map(Some)],
        prop_oneof![Just(None), arb_max_limit().prop_map(Some)],
        prop::collection::vec(arb_runtime_dep_string(), 0..=5),
        prop::collection::vec(arb_other_entry(), 0..=5),
    );
    (base, mid).prop_map(
        |(
            (
                name,
                description,
                id,
                vsn,
                modules,
                registered,
                applications,
                optional_applications,
                env,
                mod_callback,
            ),
            (start_phases, included_applications, max_p, max_t, runtime_dependencies, other),
        )| App {
            name,
            description,
            id,
            vsn,
            modules,
            registered,
            applications,
            optional_applications,
            env,
            mod_callback,
            start_phases,
            included_applications,
            max_p,
            max_t,
            runtime_dependencies,
            other,
        },
    )
}

// ---------------------------------------------------------------------------
// The round-trip property test
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn prop_render_from_source_bytes_round_trips(app in arb_app()) {
        let rendered = render(&app);
        assert!(!rendered.is_empty(), "render must not produce empty output");

        let parsed = from_source_bytes(rendered.as_bytes())
            .unwrap_or_else(|e| panic!(
                "from_source_bytes failed on render output: {e}\nrendered:\n{rendered}"
            ));

        prop_assert_eq!(parsed, app);
    }
}

// ---------------------------------------------------------------------------
// Real-fixture round-trip
// ---------------------------------------------------------------------------

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("could not read fixture {name}: {e}"))
}

/// The reserved directive heads cannot round-trip through a `VcsTagged`:
/// the parser reads `{cmd, _}` / `{file, _}` as the typed string forms, so
/// a generated `VcsTagged` carrying one would re-parse as a different
/// variant (or fail outright on a non-charlist arg). The `arb_vsn`
/// generator filters them for exactly this reason; this test pins the
/// hazard itself.
#[test]
fn reserved_vcs_head_does_not_round_trip_through_vcs_tagged() {
    for head in ["cmd", "file"] {
        let app = App {
            name: Atom::from_utf8(b"foo").unwrap(),
            description: None,
            id: None,
            vsn: Some(Vsn::VcsTagged {
                vcs: Atom::from_utf8(head.as_bytes()).unwrap(),
                args: Term::Atom(Atom::from_utf8(b"short").unwrap()),
            }),
            modules: vec![],
            registered: vec![],
            applications: vec![],
            optional_applications: vec![],
            env: vec![],
            mod_callback: None,
            start_phases: None,
            included_applications: vec![],
            max_p: None,
            max_t: None,
            runtime_dependencies: vec![],
            other: vec![],
        };
        let rendered = render(&app);
        assert!(
            from_source_bytes(rendered.as_bytes()).is_err(),
            "VcsTagged with reserved head {head:?} must not round-trip; got:\n{rendered}"
        );
    }
}

#[test]
fn real_fixtures_round_trip() {
    for name in &[
        "kernel.app.src",
        "stdlib.app.src",
        "sasl.app.src",
        "runtime_tools.app.src",
        "full_properties.app.src",
    ] {
        let bytes = fixture(name);

        let app1 = from_source_bytes(&bytes)
            .unwrap_or_else(|e| panic!("{name}: initial parse failed: {e}"));

        let rendered = render(&app1);
        assert!(!rendered.is_empty(), "{name}: render produced empty output");

        let app2 = from_source_bytes(rendered.as_bytes()).unwrap_or_else(|e| {
            panic!("{name}: re-parse of rendered output failed: {e}\nrendered:\n{rendered}")
        });

        assert_eq!(
            app1, app2,
            "{name}: render->parse did not reproduce the original App"
        );
        eprintln!("{name}: round-trip ok ({} modules)", app1.modules.len());
    }
}
