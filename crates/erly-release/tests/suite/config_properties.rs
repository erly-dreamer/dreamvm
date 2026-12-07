//! Property tests for the `config` module.
//!
//! - **vm.args**: generated flags rendered by the test-local
//!   `render_vmargs` and parsed once by `parse_vm_args` yield the same
//!   flag names and arguments in order.
//! - **sys.config**: render_sys_config -> parse_sys_config yields a
//!   structurally-equal SysConfig. Whitespace and comments are not
//!   preserved; equality is structural.
//! - **Non-panic samples**: random byte vectors of up to 128 bytes parse
//!   to a value or a typed error. These are sampled checks, not
//!   resource bounds for arbitrary-length input.

use erly_etf::{BigInt, EtfFloat, Sign, Term};
use erly_release::config::{
    SysConfig, SysConfigEntry, VmArgs, VmArgsError, parse_sys_config, parse_vm_args,
    render_sys_config,
};
use erly_symbols::Atom;
use proptest::prelude::*;

// ===========================================================================
// vm.args generators
// ===========================================================================

/// Generate a single plain token of 1..=16 characters from
/// `[a-zA-Z0-9_./@:]`. It avoids whitespace, `#` (comment marker), quote
/// and backslash syntax, and the leading `-` / `+` (reserved for the
/// flag-name slot). Quoting and escaping have their own expected-value
/// unit tests beside `parse_vm_args`.
fn arb_arg_token() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9_./@:][a-zA-Z0-9_./@:]{0,15}".prop_map(|s| s.to_string())
}

/// Generate one full vm.args flag.
fn arb_flag() -> impl Strategy<Value = (String, Vec<String>)> {
    (
        prop_oneof![
            "-[a-z][a-z_]{0,8}".prop_map(|s| s.to_string()),
            "\\+[A-Za-z]{1,3}".prop_map(|s| s.to_string()),
        ],
        proptest::collection::vec(arb_arg_token(), 0..=2),
    )
}

/// Render flags back to vm.args text.
fn render_vmargs(flags: &[(String, Vec<String>)]) -> String {
    let mut out = String::new();
    for (name, args) in flags {
        out.push_str(name);
        for a in args {
            out.push(' ');
            out.push_str(a);
        }
        out.push('\n');
    }
    out
}

// ===========================================================================
// sys.config generators
// ===========================================================================

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom")
}

/// Generate a valid atom name, including names that require quoting in
/// Erlang source.
fn arb_atom() -> impl Strategy<Value = Atom> {
    prop_oneof![
        "[a-z][a-z0-9_]{0,10}".prop_map(|s| Atom::from_utf8(s.as_bytes()).unwrap()),
        Just(atom("Elixir.Foo")),
        Just(atom("Upper")),
        Just(atom("app.config")),
    ]
}

/// Leaf Term that can legally appear as a sys.config env value and
/// round-trips through `erly_etf::consult`'s print_term -> parse_term.
///
/// Excludes Pid/Port/Reference/NewFun (runtime-only, no source syntax)
/// and bitstrings (source syntax exists, but they are outside this
/// generator's domain).
fn arb_leaf_term() -> impl Strategy<Value = Term> {
    prop_oneof![
        // Atom
        arb_atom().prop_map(Term::Atom),
        // SmallInteger (0..=255)
        (0u8..=255u8).prop_map(Term::SmallInteger),
        // Integer (i32, outside SmallInteger range so they don't collapse)
        prop_oneof![
            (256i32..=32767i32).prop_map(Term::Integer),
            (-32768i32..=-1i32).prop_map(Term::Integer),
        ],
        // BigInt (small magnitude for speed)
        (2_147_483_648i64..=4_294_967_295i64).prop_map(|v| {
            let mut digits = Vec::new();
            let mut mag = v as u64;
            while mag > 0 {
                digits.push((mag & 0xFF) as u8);
                mag >>= 8;
            }
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                digits,
            })
        }),
        // Float (finite, avoids NaN/Inf)
        (-1e6f64..=1e6f64).prop_map(|f| Term::Float(EtfFloat::try_from(f).unwrap())),
        // Binary
        proptest::collection::vec(any::<u8>(), 0..8).prop_map(Term::Binary),
        // Map with 0..=3 distinct atom keys (a duplicate key is a parse
        // error).
        proptest::collection::btree_map(arb_atom(), arb_leaf_scalar(), 0..=3)
            .prop_map(|m| { Term::Map(m.into_iter().map(|(k, v)| (Term::Atom(k), v)).collect()) }),
        // Nil
        Just(Term::Nil),
    ]
}

fn arb_leaf_scalar() -> impl Strategy<Value = Term> {
    prop_oneof![
        arb_atom().prop_map(Term::Atom),
        (0u8..=255u8).prop_map(Term::SmallInteger),
        (256i32..=32767i32).prop_map(Term::Integer),
        Just(Term::Nil),
    ]
}

/// Recursive Term generator with bounded depth (max 3 levels).
///
/// Produces Tuple and proper List in addition to leaves. Improper lists
/// are excluded: as env *values* they are legal, but they complicate
/// generators and the leaf/tuple/list space already exercises the
/// round-trip thoroughly.
fn arb_term() -> impl Strategy<Value = Term> {
    arb_leaf_term().prop_recursive(3, 32, 6, |inner| {
        prop_oneof![
            // Tuple
            proptest::collection::vec(inner.clone(), 0..6).prop_map(Term::Tuple),
            // Proper list: require at least 1 element. An empty
            // `Term::List { elements: [], tail: Nil }` is non-canonical:
            // it prints as `[]` and parses back as `Term::Nil`, which
            // `empty_list_value_parses_back_as_nil` pins below.
            proptest::collection::vec(inner.clone(), 1..6).prop_map(|elements| Term::List {
                elements,
                tail: Box::new(Term::Nil),
            }),
        ]
    })
}

/// Generate one env pair (atom key, arbitrary term value).
fn arb_env_pair() -> impl Strategy<Value = (Atom, Term)> {
    (arb_atom(), arb_term())
}

/// Generate an include path of 1..=21 characters from `[a-zA-Z0-9._/-]`.
///
/// These constraints ensure the path is a valid include path that
/// round-trips: render_sys_config encodes it as a charlist
/// (list of codepoints), which parse_sys_config decodes back to the
/// same String via string_to_utf8.
fn arb_include_path() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9._/-][a-zA-Z0-9._/-]{0,20}".prop_map(|s| s.to_string())
}

/// Generate one SysConfigEntry.
fn arb_sys_config_entry() -> impl Strategy<Value = SysConfigEntry> {
    prop_oneof![
        // App entry: atom name, up to 4 env pairs.
        (arb_atom(), proptest::collection::vec(arb_env_pair(), 0..=4),)
            .prop_map(|(name, env)| SysConfigEntry::App { name, env }),
        // Include entry.
        arb_include_path().prop_map(|path| SysConfigEntry::Include { path }),
    ]
}

/// Generate a SysConfig with up to 5 entries.
fn arb_sys_config() -> impl Strategy<Value = SysConfig> {
    proptest::collection::vec(arb_sys_config_entry(), 0..=5)
        .prop_map(|entries| SysConfig { entries })
}

// ===========================================================================
// Property tests
// ===========================================================================

proptest! {
        #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    // -----------------------------------------------------------------------
    // vm.args
    // -----------------------------------------------------------------------

    #[test]
    fn vmargs_round_trip(flags in proptest::collection::vec(arb_flag(), 0..=10)) {
        let text = render_vmargs(&flags);
        let parsed: VmArgs = parse_vm_args(text.as_bytes())
            .expect("generator yields valid vm.args");
        prop_assert_eq!(parsed.flags.len(), flags.len());
        for (parsed_flag, (name, args)) in parsed.flags.iter().zip(flags.iter()) {
            prop_assert_eq!(&parsed_flag.name, name);
            let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
            prop_assert_eq!(&parsed_flag.args, &args);
        }
    }

    #[test]
    fn vmargs_never_panics_on_random_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..=128)) {
        // Tighten the "doesn't panic" property to a typed-outcome property:
        // every input either parses or surfaces InvalidUtf8 / MalformedFlag.
        // Catches a future regression that turns an error path into a panic.
        let parsed = parse_vm_args(&bytes);
        prop_assert!(
            matches!(
                parsed,
                Ok(_) | Err(VmArgsError::InvalidUtf8 { .. } | VmArgsError::MalformedFlag { .. })
            ),
            "{parsed:?}"
        );
    }

    #[test]
    fn sysconfig_never_panics_on_random_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..=128)) {
        // parse_sys_config must return Result or Ok, never panic, for arbitrary
        // input. Mirrors the vm.args proptest above.
        let _ = parse_sys_config(&bytes);
    }

    // -----------------------------------------------------------------------
    // sys.config
    // -----------------------------------------------------------------------

    #[test]
    fn sysconfig_round_trip(cfg in arb_sys_config()) {
        let rendered = render_sys_config(&cfg);
        let parsed = parse_sys_config(rendered.as_bytes())
            .expect("render_sys_config must produce valid sys.config bytes");
        prop_assert_eq!(
            parsed,
            cfg,
            "structural round-trip failed: rendered={:?}",
            rendered,
        );
    }
}

/// A constructed empty `Term::List` renders as `[]`, which the parser reads
/// back as the canonical `Term::Nil`.
#[test]
fn empty_list_value_parses_back_as_nil() {
    let env_value = |value| SysConfig {
        entries: vec![SysConfigEntry::App {
            name: atom("a"),
            env: vec![(atom("a"), value)],
        }],
    };
    let rendered = render_sys_config(&env_value(Term::List {
        elements: Vec::new(),
        tail: Box::new(Term::Nil),
    }));
    let parsed = parse_sys_config(rendered.as_bytes()).expect("renders valid sys.config");
    assert_eq!(parsed, env_value(Term::Nil));
}
