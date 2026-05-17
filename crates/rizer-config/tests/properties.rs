//! Property tests for rizer-config.
//!
//! v0.1 covers vm.args round-trip (parse -> emit -> parse yields the
//! same flag set). sys.config round-trip is deferred -- it would
//! require a print_term-aware emitter, which `rizer-erl-term`
//! already exposes; layering an SysConfig-roundtrip on top is
//! straightforward future work but not needed for v0.1
//! correctness coverage (which is provided by structural
//! validation against rizer-erl-term's already-oracle-backed
//! parser per ADR 0010).

use proptest::prelude::*;
use rizer_config::{VmArgs, VmArgsError, parse_vm_args};

/// Generate a single non-whitespace token. ASCII letters and digits;
/// avoids `#` (comment marker) and the leading `-` / `+` (those are
/// reserved for the flag-name slot).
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
fn render(flags: &[(String, Vec<String>)]) -> String {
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

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    #[test]
    fn vmargs_round_trip(flags in proptest::collection::vec(arb_flag(), 0..=10)) {
        let text = render(&flags);
        let parsed: VmArgs = parse_vm_args(text.as_bytes())
            .expect("generator yields valid vm.args");
        prop_assert_eq!(parsed.flags.len(), flags.len());
        for (parsed_flag, (name, args)) in parsed.flags.iter().zip(flags.iter()) {
            prop_assert_eq!(&parsed_flag.name, name);
            prop_assert_eq!(&parsed_flag.args, args);
        }
    }

    #[test]
    fn vmargs_never_panics_on_random_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..=128)) {
        // Tighten the "doesn't panic" property to a typed-outcome property:
        // every input either parses or surfaces InvalidUtf8 / MalformedFlag.
        // Catches a future regression that turns an error path into a panic.
        match parse_vm_args(&bytes) {
            Ok(_) => {}
            Err(VmArgsError::InvalidUtf8 { .. }) | Err(VmArgsError::MalformedFlag { .. }) => {}
        }
    }
}
