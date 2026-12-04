//! Differential oracle: erly-config `parse_vm_args` vs the real OTP
//! `init:get_arguments/0` parse of an `-args_file`.
//!
//! The committed oracle (`tests/fixtures/vm_args_oracle.toml`) captures,
//! per fixture:
//!
//! - `content`   -- the literal vm.args bytes this test re-parses with
//!   `parse_vm_args` (the exact bytes OTP booted over).
//! - `reply_hex` -- `term_to_binary` hex of the child node's
//!   `init:get_arguments()` return value: OTP's authoritative parse of
//!   the args-file flags. The capture is static; no automatic
//!   regeneration route exists in this tree.
//!
//! ## Differential boundary
//!
//! `init:get_arguments/0` reports the `-`-prefixed flags an args file
//! contributes, with the leading `-` stripped and the per-flag argument
//! list grouped, in source order. It does NOT report:
//!
//! - `+`-prefixed emulator flags (`+K`, `+P`, ...): consumed by the
//!   emulator, never seen by `init`.
//! - `-env`: consumed by `erlexec` to set an OS environment variable;
//!   never reaches `init`.
//!
//! OTP also *prepends* runtime-injected flags (`root`, `bindir`,
//! `progname`, `home`) and *appends* the boot flags from the probe's
//! own command line (`boot start_clean`, `noshell`). Every capture
//! shares that envelope, so the test strips it positionally and then
//! walks the fixture-owned rows in order: each row must be matched by
//! the next init-visible flag of our parse, except the `noshell` row
//! erlexec synthesizes directly before a `-noinput` row (verified on
//! the pinned OTP: `-noinput` expands to `-noinput -noshell` in the
//! init-visible stream). Nothing may be left over: a fixture-owned
//! flag our parse dropped would surface as an unconsumed row, and a
//! flag our parse invented would fail the in-order match. Both
//! directions are covered, with each flag's name AND argument list
//! matching exactly.
//!
//! The test also asserts, per fixture, that the excluded flags (`+`-flags,
//! `-env`) the parse recovers equal hand-written expectations taken from
//! the fixture content, so the exclusion is a boundary property of
//! `init`, not a hole in our parse.
//!
//! Test runs by default -- committed bytes need no live OTP at test time.
//!
//! See ADR 0008 for the oracle discipline.

use erly_etf::{Term, decode_with_prefix};
use erly_release::config::{VmFlag, parse_vm_args};

const ORACLE_TOML: &str = include_str!("../fixtures/vm_args_oracle.toml");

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
    content: String,
    reply_hex: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    assert!(!parsed.entry.is_empty(), "oracle has at least one entry");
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

/// One flag as OTP's `init:get_arguments/0` reports it: `(name, args)`.
/// The name has no leading `-`; args is the grouped argument list.
type OtpFlag = (String, Vec<String>);

/// Decode `reply_hex` into the list of `(name, args)` flags OTP reported.
///
/// `init:get_arguments/0` returns a proper list of `{atom, [String]}`
/// tuples, where each `String` is an Erlang charlist (list of code
/// points). Any other shape is an oracle-corruption bug, not a soft
/// failure, so this panics loudly.
fn otp_flags(entry: &Entry) -> Vec<OtpFlag> {
    let bytes = hex_decode(&entry.reply_hex);
    let mut term = decode_with_prefix(&bytes).expect("captured reply decodes via erly-etf");
    let elements = match &mut term {
        Term::Nil => return vec![],
        Term::List { elements, tail } => {
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "{}: init:get_arguments() must be a proper list",
                entry.description
            );
            std::mem::take(elements)
        }
        other => panic!(
            "{}: init:get_arguments() must be a list, got {other:?}",
            entry.description
        ),
    };
    elements
        .into_iter()
        .map(|t| otp_flag_tuple(entry, t))
        .collect()
}

/// Decode one `{atom, [String]}` tuple into `(name, args)`.
fn otp_flag_tuple(entry: &Entry, mut term: Term) -> OtpFlag {
    let mut fields = match &mut term {
        Term::Tuple(fields) if fields.len() == 2 => std::mem::take(fields),
        other => panic!(
            "{}: each init arg must be a 2-tuple, got {other:?}",
            entry.description
        ),
    };
    let args_term = fields.pop().expect("len == 2");
    let name_term = fields.pop().expect("len == 2");
    let name = match &name_term {
        Term::Atom(a) => a.as_str().to_owned(),
        other => panic!(
            "{}: init arg name must be an atom, got {other:?}",
            entry.description
        ),
    };
    let mut args_term = args_term;
    let args = match &mut args_term {
        Term::Nil => vec![],
        Term::List { elements, tail } => {
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "{}: init arg value list must be proper",
                entry.description
            );
            std::mem::take(elements)
                .into_iter()
                .map(|e| charlist_to_string(entry, e))
                .collect()
        }
        other => panic!(
            "{}: init arg value must be a list, got {other:?}",
            entry.description
        ),
    };
    (name, args)
}

/// Decode an Erlang charlist `Term` (list of code-point integers, or a
/// `STRING_EXT`-decoded list of small integers) into a Rust `String`.
fn charlist_to_string(entry: &Entry, mut term: Term) -> String {
    let elements = match &mut term {
        Term::Nil => return String::new(),
        Term::List { elements, tail } => {
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "{}: charlist must be a proper list",
                entry.description
            );
            std::mem::take(elements)
        }
        other => panic!(
            "{}: init arg element must be a charlist, got {other:?}",
            entry.description
        ),
    };
    elements
        .into_iter()
        .map(|e| {
            let code = match e {
                Term::SmallInteger(n) => u32::from(n),
                Term::Integer(n) if n >= 0 => n as u32,
                other => panic!(
                    "{}: charlist element must be a non-neg integer, got {other:?}",
                    entry.description
                ),
            };
            char::from_u32(code).unwrap_or_else(|| {
                panic!(
                    "{}: charlist code point {code} is not a valid char",
                    entry.description
                )
            })
        })
        .collect()
}

/// True for flags OTP's `init` never reports: `+`-prefixed emulator
/// flags and `-env` (consumed by erlexec). These exercise our tokenizer
/// but are excluded from the init-visible subsequence comparison.
fn init_invisible(flag: &VmFlag) -> bool {
    flag.name.starts_with('+') || flag.name == "-env"
}

/// Project a parsed `VmFlag` to the `(name, args)` shape OTP reports:
/// strip the leading `-`, keep the args verbatim.
fn project(flag: &VmFlag) -> OtpFlag {
    let name = flag.name.strip_prefix('-').unwrap_or(&flag.name).to_owned();
    (name, flag.args.clone())
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

/// Flag names init injects before the args-file flags, in capture order.
const INJECTED_PREFIX: [&str; 4] = ["root", "bindir", "progname", "home"];

/// Flag names the probe's own command line appends after the args-file
/// flags, in capture order.
const INJECTED_SUFFIX: [&str; 2] = ["boot", "noshell"];

#[test]
fn vm_args_parse_matches_otp_get_arguments() {
    let entries = load_oracle();
    for entry in &entries {
        let parsed = parse_vm_args(entry.content.as_bytes())
            .unwrap_or_else(|e| panic!("{}: parse_vm_args failed: {e:?}", entry.description));

        let otp = otp_flags(entry);

        // Our init-visible projection, in source order.
        let ours: Vec<OtpFlag> = parsed
            .flags
            .iter()
            .filter(|f| !init_invisible(f))
            .map(project)
            .collect();

        assert!(
            !ours.is_empty(),
            "{}: fixture must contribute at least one init-visible flag",
            entry.description
        );

        // Every capture shares the same envelope: init prepends the
        // runtime-injected flags and the probe appends its boot flags.
        // Strip those known rows positionally, then walk the
        // fixture-owned rows in order (see the module header for the one
        // synthesized-row exception). Nothing may be left unconsumed: a
        // dropped fixture flag surfaces there, and an invented one fails
        // the in-order match.
        assert!(
            otp.len() >= INJECTED_PREFIX.len() + INJECTED_SUFFIX.len(),
            "{}: OTP output too short for the capture envelope: {otp:?}",
            entry.description
        );
        let suffix_start = otp.len() - INJECTED_SUFFIX.len();
        let prefix_names: Vec<&str> = otp[..INJECTED_PREFIX.len()]
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(
            prefix_names, INJECTED_PREFIX,
            "{}: unexpected injected prefix: {otp:?}",
            entry.description
        );
        let suffix_names: Vec<&str> = otp[suffix_start..]
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(
            suffix_names, INJECTED_SUFFIX,
            "{}: unexpected injected suffix: {otp:?}",
            entry.description
        );
        let fixture_owned = &otp[INJECTED_PREFIX.len()..suffix_start];

        let mut consumed = 0usize;
        for want in &ours {
            // erlexec expands `-noinput` into `-noinput -noshell` in the
            // init-visible stream (pinned-OTP behaviour), so the `noshell`
            // row directly before the `noinput` row we are about to match
            // is synthesized, not a fixture flag.
            if want.0 == "noinput"
                && matches!(fixture_owned.get(consumed), Some((name, _)) if name == "noshell")
            {
                consumed += 1;
            }
            assert_eq!(
                fixture_owned.get(consumed),
                Some(want),
                "{}: parsed flag {want:?} not found (in order) in OTP \
                 init:get_arguments() output {otp:?}",
                entry.description
            );
            consumed += 1;
        }
        assert!(
            consumed == fixture_owned.len(),
            "{}: OTP reports init-visible rows our parse did not recover: {:?}",
            entry.description,
            &fixture_owned[consumed..]
        );
    }
}

/// The `+`-flags and `-env` excluded from the differential are not a
/// hole in our parser: for every fixture, the excluded rows the parse
/// recovers must equal this table exactly -- same flags, same order,
/// same arguments. The expectations are hand-written from the committed
/// fixture content, independent of `parse_vm_args`, so a dropped row
/// (e.g. `+W warn` lost from the emulator fixture) fails even though
/// the parse-then-inspect shape alone would tolerate it. This keeps
/// the exclusion a property of `init`'s boundary, not of the parser.
/// A fixture's excluded row: flag name and its arguments, as parsed.
type ExcludedRow = (String, Vec<String>);

#[test]
fn excluded_flags_are_still_parsed() {
    /// Fixture description -> its expected excluded rows in source order.
    /// A data table; the nested slice shape is the row grammar itself.
    #[allow(clippy::type_complexity)]
    const EXPECTED_EXCLUDED: &[(&str, &[(&str, &[&str])])] = &[
        ("name and setcookie", &[]),
        ("sname short-name node", &[]),
        ("multi-value user flag", &[]),
        ("repeated -pa code-path flags", &[]),
        ("argument-less boot flags", &[]),
        ("proto_dist and kernel config flags", &[]),
        ("comments and blank lines elided", &[]),
        (
            "emulator + flags alongside -flags",
            &[("+K", &["true"]), ("+P", &["1048576"]), ("+W", &["warn"])],
        ),
        (
            "env flag consumed by erlexec",
            &[("-env", &["DISPLAY", ":0"])],
        ),
        (
            "representative mixed vm.args",
            &[("+K", &["true"]), ("+P", &["1048576"])],
        ),
    ];

    let entries = load_oracle();
    for (description, expected) in EXPECTED_EXCLUDED {
        let entry = entries
            .iter()
            .find(|e| &e.description == description)
            .unwrap_or_else(|| panic!("oracle entry {description:?} must exist"));
        let parsed = parse_vm_args(entry.content.as_bytes())
            .unwrap_or_else(|e| panic!("{description}: parse_vm_args failed: {e:?}"));

        let excluded: Vec<ExcludedRow> = parsed
            .flags
            .iter()
            .filter(|f| init_invisible(f))
            .map(|f| (f.name.clone(), f.args.clone()))
            .collect();
        let expected: Vec<ExcludedRow> = expected
            .iter()
            .map(|(name, args)| {
                (
                    name.to_string(),
                    args.iter().map(|a| a.to_string()).collect(),
                )
            })
            .collect();

        assert_eq!(
            excluded, expected,
            "{description}: excluded-flag recovery must match the independent \
             expectation exactly (same flags, same order, same arguments); \
             content:\n{}",
            entry.content
        );
    }
}
