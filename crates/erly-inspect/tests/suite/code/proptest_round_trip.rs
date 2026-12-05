// Round-trip property tests for the `code` RPC codec in `erly-inspect`.
//
// The RPC codec pattern is asymmetric: encoders produce RPC *request*
// envelopes; decoders consume RPC *replies*. Coverage falls into two shapes:
//
// Encoder structural assertions (request side):
//   encode_*_call(input) -> RpcEnvelope
//       module == "code"
//       function == expected_atom
//       args encodes input correctly
//
// Decoder round-trips (reply side, where a constructible Term exists):
//   build_term(x) -> parse_*_reply(term) -> x
//
// Covered:
//   - `encode_which_call`              -- arbitrary module atom
//   - `encode_module_status_call`      -- arbitrary module atom
//   - `encode_module_status_list_call` -- list of module atoms (0..8)
//   - `encode_purge_call`              -- arbitrary module atom
//   - `encode_soft_purge_call`         -- arbitrary module atom
//   - `parse_module_status_list_reply` -- Vec<(Atom, ModuleStatus)> round-trip
//   - `parse_get_path_reply`           -- Vec<String> charlist round-trip
//                                        (ASCII and non-ASCII codepoints)
//
// Zero-argument encoders (all_loaded, module_status_all, get_path, get_mode)
// are covered by the unit tests in `suite/code/encoding.rs`. Proptest adds no
// value for zero-argument encoders.

use erly_etf::Term;
use erly_symbols::Atom;
use proptest::prelude::*;

use erly_inspect::code::{
    ModuleStatus, encode_module_status_call, encode_module_status_list_call, encode_purge_call,
    encode_soft_purge_call, encode_which_call, parse_get_path_reply,
    parse_module_status_list_reply,
};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

/// Generated module names: short lower_snake_case ASCII atoms. This is the
/// subset this suite selects, well under OTP's atom-length cap and valid as
/// a module atom, not the full space of atoms OTP accepts as module names.
fn arb_module_atom() -> impl Strategy<Value = Atom> {
    proptest::string::string_regex("[a-z][a-z0-9_]{0,20}")
        .expect("valid regex")
        .prop_map(|s| s.parse::<Atom>().expect("atom fits OTP cap"))
}

/// All four ModuleStatus variants.
fn arb_module_status() -> impl Strategy<Value = ModuleStatus> {
    prop_oneof![
        Just(ModuleStatus::NotLoaded),
        Just(ModuleStatus::Loaded),
        Just(ModuleStatus::Modified),
        Just(ModuleStatus::Removed),
    ]
}

/// ASCII-only path strings: OTP path charlists decode to valid Unicode paths.
fn arb_path_string() -> impl Strategy<Value = String> {
    proptest::string::string_regex("[a-zA-Z0-9/._-]{0,40}").expect("valid regex")
}

/// Path strings carrying one non-ASCII scalar, so the round-trip also
/// exercises the wider `Integer` codepoint branch of the charlist builder.
fn arb_non_ascii_path_string() -> impl Strategy<Value = String> {
    proptest::string::string_regex("[a-zA-Z0-9/._-]{0,20}[äåů][a-zA-Z0-9/._-]{0,20}")
        .expect("valid regex")
}

// ---------------------------------------------------------------------------
// Term builders
// ---------------------------------------------------------------------------

/// Build a `module_status/1` list reply: `[{Module, Status}]`.
fn build_module_status_list_term(pairs: &[(Atom, ModuleStatus)]) -> Term {
    if pairs.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = pairs
        .iter()
        .map(|(m, s)| {
            let status_atom = match s {
                ModuleStatus::NotLoaded => "not_loaded",
                ModuleStatus::Loaded => "loaded",
                ModuleStatus::Modified => "modified",
                ModuleStatus::Removed => "removed",
            };
            Term::Tuple(vec![Term::Atom(m.clone()), atom_term(status_atom)])
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

/// Build a `get_path/0` reply: a list of charlists.
///
/// Each path entry is a charlist in the decoder's expected in-memory shape:
/// byte-valued scalars as `SmallInteger`, wider scalars as `Integer`, the
/// same shape the production `str_to_charlist` encoder emits before the ETF
/// writer serializes it onto the wire.
fn build_get_path_term(paths: &[String]) -> Term {
    if paths.is_empty() {
        return Term::Nil;
    }
    let path_terms: Vec<Term> = paths.iter().map(|p| string_to_charlist(p)).collect();
    Term::List {
        elements: path_terms,
        tail: Box::new(Term::Nil),
    }
}

fn string_to_charlist(s: &str) -> Term {
    if s.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = s
        .chars()
        .map(|c| {
            let n = c as u32;
            if n <= u8::MAX as u32 {
                Term::SmallInteger(n as u8)
            } else {
                Term::Integer(n as i32)
            }
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// Structural assertion helpers
// ---------------------------------------------------------------------------

fn assert_mf(env: &erly_inspect::code::RpcEnvelope, module: &str, function: &str) {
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
}

fn assert_single_atom_arg(env: &erly_inspect::code::RpcEnvelope, expected: &Atom) {
    match &env.args {
        Term::List { elements, tail } if elements.len() == 1 => {
            assert!(matches!(tail.as_ref(), Term::Nil), "args tail not Nil");
            assert_eq!(
                elements[0],
                Term::Atom(expected.clone()),
                "arg atom mismatch: expected {expected:?}"
            );
        }
        other => panic!("expected single-element args list, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

proptest! {

    /// `encode_which_call` structural check: any module atom ->
    /// module=code, function=which, args=[module_atom].
    #[test]
    fn structural_which(module in arb_module_atom()) {
        let env = encode_which_call(&module);
        assert_mf(&env, "code", "which");
        assert_single_atom_arg(&env, &module);
    }

    /// `encode_module_status_call` structural check: any module atom ->
    /// module=code, function=module_status, args=[module_atom].
    #[test]
    fn structural_module_status_single(module in arb_module_atom()) {
        let env = encode_module_status_call(&module);
        assert_mf(&env, "code", "module_status");
        assert_single_atom_arg(&env, &module);
    }

    /// `encode_module_status_list_call` structural check: list of module
    /// atoms -> module=code, function=module_status,
    /// args=[list_of_module_atoms].
    ///
    /// The list form passes a list as the single argument; OTP distinguishes
    /// the list clause from the single-atom clause via `is_list(Modules)`.
    #[test]
    fn structural_module_status_list(
        modules in prop::collection::vec(arb_module_atom(), 0..=6)
    ) {
        let env = encode_module_status_list_call(modules.clone());
        assert_mf(&env, "code", "module_status");
        // args is a single-element list whose element is the module list.
        let module_list_term = match &env.args {
            Term::List { elements, tail } if elements.len() == 1 => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                &elements[0]
            }
            other => panic!("expected single-element outer args, got {other:?}"),
        };
        // Now check the inner module list.
        if modules.is_empty() {
            prop_assert_eq!(module_list_term, &Term::Nil);
        } else {
            match module_list_term {
                Term::List { elements, tail } => {
                    assert!(matches!(tail.as_ref(), Term::Nil));
                    prop_assert_eq!(elements.len(), modules.len());
                    for (term, module) in elements.iter().zip(modules.iter()) {
                        prop_assert_eq!(term, &Term::Atom(module.clone()));
                    }
                }
                other => panic!("inner module list is not a List: {other:?}"),
            }
        }
    }

    /// `encode_purge_call` structural check: any module atom ->
    /// module=code, function=purge, args=[module_atom].
    #[test]
    fn structural_purge(module in arb_module_atom()) {
        let env = encode_purge_call(&module);
        assert_mf(&env, "code", "purge");
        assert_single_atom_arg(&env, &module);
    }

    /// `encode_soft_purge_call` structural check: any module atom ->
    /// module=code, function=soft_purge, args=[module_atom].
    #[test]
    fn structural_soft_purge(module in arb_module_atom()) {
        let env = encode_soft_purge_call(&module);
        assert_mf(&env, "code", "soft_purge");
        assert_single_atom_arg(&env, &module);
    }

    /// `parse_module_status_list_reply` round-trip: arbitrary Vec<(Atom,
    /// ModuleStatus)> -> [{Module, StatusAtom}] list Term -> parse ->
    /// assert pairs recovered.
    ///
    /// Covers all four ModuleStatus variants generatively.
    #[test]
    fn roundtrip_module_status_list(
        pairs in prop::collection::vec(
            (arb_module_atom(), arb_module_status()),
            0..=8
        )
    ) {
        let term = build_module_status_list_term(&pairs);
        let decoded = parse_module_status_list_reply(term, "code:module_status/1[list]")
            .unwrap_or_else(|e| panic!("decode failed: {e}"));
        prop_assert_eq!(decoded.len(), pairs.len());
        for (got, expected) in decoded.iter().zip(pairs.iter()) {
            prop_assert_eq!(&got.0, &expected.0);
            prop_assert_eq!(&got.1, &expected.1);
        }
    }

    /// `parse_get_path_reply` round-trip: arbitrary Vec<String> (ASCII paths)
    /// -> list of charlists -> parse -> strings recovered.
    ///
    /// Exercises the charlist decoder path on the SmallInteger codepoint
    /// branch. OTP sends code paths as charlists (list of codepoint
    /// integers) over dist.
    #[test]
    fn roundtrip_get_path(
        paths in prop::collection::vec(arb_path_string(), 0..=6)
    ) {
        let term = build_get_path_term(&paths);
        let decoded = parse_get_path_reply(term)
            .unwrap_or_else(|e| panic!("decode failed for paths {paths:?}: {e}"));
        prop_assert_eq!(decoded.len(), paths.len());
        for (got, expected) in decoded.iter().zip(paths.iter()) {
            prop_assert_eq!(got, expected);
        }
    }

    /// Same round-trip with one non-ASCII scalar per path, exercising the
    /// wider `Integer` codepoint branch of both the charlist builder and
    /// the decoder.
    #[test]
    fn roundtrip_get_path_non_ascii(
        paths in prop::collection::vec(arb_non_ascii_path_string(), 1..=6)
    ) {
        let term = build_get_path_term(&paths);
        let decoded = parse_get_path_reply(term)
            .unwrap_or_else(|e| panic!("decode failed for paths {paths:?}: {e}"));
        prop_assert_eq!(decoded.len(), paths.len());
        for (got, expected) in decoded.iter().zip(paths.iter()) {
            prop_assert_eq!(got, expected);
        }
    }
}
