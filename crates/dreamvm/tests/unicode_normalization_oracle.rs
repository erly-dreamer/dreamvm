//! Unicode normalization differential oracle (ADR 0008).
//!
//! Drives DREAM through the `unicode` / `unicode_util` / `string`
//! normalization surface and asserts byte/codepoint-exact equality with
//! pinned OTP 29.0.1 (Unicode 17.0 -- `unicode_util:spec_version()` is
//! `{17,0}`). Every expected value below was captured from OTP via
//! `mise exec -- escript`; if DREAM diverges, fix DREAM, not the value.
//!
//! # Surface
//!
//! - `unicode:characters_to_nfc_list/1`, `characters_to_nfc_binary/1`,
//!   `characters_to_nfd_list/1`, `characters_to_nfd_binary/1`,
//!   `characters_to_nfkc_list/1`, `characters_to_nfkc_binary/1`,
//!   `characters_to_nfkd_list/1` -- the UAX#15 canonical/compatibility
//!   normalization forms (OTP 20+).
//! - `string:to_graphemes/1` -- UAX#29 extended grapheme cluster breaking
//!   (ZWJ emoji, regional-indicator flags, combining marks).
//! - `string:equal/4` with `nfc`/`nfd` normalization.
//!
//! The cases pin the canonical UAX#15 worked examples: precomposed vs
//! decomposed accents, Hangul composition/decomposition (the algorithmic
//! L/V/T jamo path), compatibility decompositions (the fi ligature,
//! superscript-2, fullwidth, roman numerals, the long FDFA arabic ligature),
//! singletons (ANGSTROM -> A-with-ring), and combining-mark canonical
//! reordering by combining class (including the Vietnamese stacked-mark case
//! where a ccc=220 dot-below sorts before a ccc=230 circumflex).
//!
//! # Why `run_scheduled`, not `Vm::call`
//!
//! These functions are implemented in OTP's loaded `unicode.beam` /
//! `unicode_util.beam` bytecode (DREAM runs OTP's real generated tables, not a
//! Rust reimplementation). `unicode:characters_to_nfc_list/1` cross-module
//! calls `unicode_util:nfc/1` and `lists:reverse/2`, so the chain needs a
//! live scheduler context (a populated cross-module module_table). The
//! convenience `Vm::call` entry runs a single function body with no
//! `proc_ctx`, so a cross-module call into another loaded *user-module* body
//! cannot resolve there -- `run_scheduled` is the production-faithful path.
//!
//! ADR 0008: real `.beam` fixtures, no mocks.

use dreamvm::Vm;
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Fixture boot
// ---------------------------------------------------------------------------

/// Boot a VM with the unicode normalization stack loaded (dependency order):
/// `lists`/`maps`/`binary` (callees of the unicode modules), then
/// `unicode_util` (the table + algorithm core), `unicode` (the chardata
/// wrappers), `string` (to_graphemes / equal), `proplists` (string callee).
fn build_vm() -> Vm {
    let mut vm = Vm::new();
    for name in [
        "lists",
        "maps",
        "binary",
        "unicode_util",
        "unicode",
        "string",
        "proplists",
    ] {
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes(name)
            .unwrap_or_else(|| panic!("otp/{name} fixture present"));
        vm.load_bytes(bytes)
            .unwrap_or_else(|e| panic!("otp/{name} must load: {e:?}"));
    }
    vm
}

// ---------------------------------------------------------------------------
// Term builders + structural comparison
// ---------------------------------------------------------------------------

/// Build a proper DREAM list from a slice of codepoints.
fn cps(slice: &[i64]) -> Term {
    slice
        .iter()
        .rev()
        .fold(Term::nil(), |t, &c| Term::cons(Term::int(c), t))
}

fn atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

/// An OTP-shaped expected term: integers, byte binaries, atoms, and nested
/// (possibly improper) lists -- enough to mirror every normalization result.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Expect {
    Int(i64),
    Atom(String),
    Bin(Vec<u8>),
    /// Proper list of items.
    List(Vec<Expect>),
}

/// Convenience for the `&'static str` literals at the call sites.
fn expect_atom(s: &str) -> Expect {
    Expect::Atom(s.to_owned())
}

/// Render a DREAM term into the `Expect` shape for an exact structural
/// comparison. Panics on a term type these oracles never produce.
fn to_expect(t: &Term) -> Expect {
    match t.view() {
        ReprView::Int(n) => Expect::Int(n),
        ReprView::Atom(a) => Expect::Atom(a.atom().as_str().to_owned()),
        ReprView::Binary(b) => Expect::Bin(b.to_vec()),
        ReprView::Nil => Expect::List(Vec::new()),
        ReprView::Cons(_, _) => {
            let mut items = Vec::new();
            let mut cur = t.clone();
            loop {
                match cur.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(h, tl) => {
                        items.push(to_expect(h));
                        cur = (*tl).clone();
                    }
                    other => panic!("improper list tail not expected here: {other:?}"),
                }
            }
            Expect::List(items)
        }
        other => panic!("unexpected term shape in normalization oracle: {other:?}"),
    }
}

/// Run an MFA through the scheduler and assert the result matches the OTP
/// golden `expected`. `label` names the case in the failure message.
fn assert_norm(vm: &Vm, label: &str, m: &str, f: &str, args: &[Term], expected: Expect) {
    let got = vm
        .run_scheduled(m, f, args)
        .unwrap_or_else(|e| panic!("[{label}] {m}:{f} raised: {e:?}"));
    let got_e = to_expect(&got);
    assert_eq!(
        got_e, expected,
        "[{label}] {m}:{f} diverged from OTP 29.0.1 (Unicode 17.0)"
    );
}

fn list(items: &[i64]) -> Expect {
    Expect::List(items.iter().map(|&i| Expect::Int(i)).collect())
}

// ---------------------------------------------------------------------------
// spec_version -- the table version DREAM must match
// ---------------------------------------------------------------------------

/// `unicode_util:spec_version()` is `{17,0}` on OTP 29.0.1 (Unicode 17.0).
/// A bump here means the committed `unicode_util.beam` fixture drifted from
/// the pinned OTP; regenerate fixtures and re-verify every case below.
///
/// OTP 29.0.1: `unicode_util:spec_version()` -> `{17,0}`.
#[test]
fn spec_version_is_unicode_17_0() {
    let vm = build_vm();
    let got = vm
        .run_scheduled("unicode_util", "spec_version", &[])
        .expect("spec_version/0");
    match got.view() {
        ReprView::Tuple(e) if e.len() == 2 => {
            assert_eq!(to_expect(&e[0]), Expect::Int(17), "major Unicode version");
            assert_eq!(to_expect(&e[1]), Expect::Int(0), "minor Unicode version");
        }
        other => panic!("spec_version must be a 2-tuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// NFC -- canonical composition
// ---------------------------------------------------------------------------

/// e + combining acute (U+0065 U+0301) composes to precomposed é (U+00E9).
/// OTP 29.0.1: `unicode:characters_to_nfc_list([16#65,16#301])` -> `[233]`.
#[test]
fn nfc_list_composes_e_acute() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfc_e_acute",
        "unicode",
        "characters_to_nfc_list",
        &[cps(&[0x65, 0x301])],
        list(&[233]),
    );
}

/// NFC binary output is the UTF-8 encoding of é.
/// OTP 29.0.1: `unicode:characters_to_nfc_binary([16#65,16#301])` -> `<<195,169>>`.
#[test]
fn nfc_binary_composes_e_acute() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfc_bin_e_acute",
        "unicode",
        "characters_to_nfc_binary",
        &[cps(&[0x65, 0x301])],
        Expect::Bin(vec![195, 169]),
    );
}

/// NFC binary from a UTF-8 binary input (not a codepoint list).
/// OTP 29.0.1: `unicode:characters_to_nfc_binary(<<16#65,16#CC,16#81>>)` -> `<<195,169>>`.
#[test]
fn nfc_binary_from_utf8_binary_input() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfc_bin_input",
        "unicode",
        "characters_to_nfc_binary",
        &[Term::binary(vec![0x65, 0xCC, 0x81])],
        Expect::Bin(vec![195, 169]),
    );
}

/// Singleton: ANGSTROM SIGN (U+212B) composes to A-with-ring-above (U+00C5).
/// OTP 29.0.1: `unicode:characters_to_nfc_list([16#212B])` -> `[197]`.
#[test]
fn nfc_singleton_angstrom_to_a_ring() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfc_angstrom",
        "unicode",
        "characters_to_nfc_list",
        &[cps(&[0x212B])],
        list(&[197]),
    );
}

/// Hangul composition (algorithmic): L jamo + V jamo (U+1100 U+1161)
/// composes to the LV syllable GA (U+AC00).
/// OTP 29.0.1: `unicode:characters_to_nfc_list([16#1100,16#1161])` -> `[44032]`.
#[test]
fn nfc_hangul_lv_composition() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfc_hangul",
        "unicode",
        "characters_to_nfc_list",
        &[cps(&[0x1100, 0x1161])],
        list(&[44032]),
    );
}

/// Canonical reordering then composition: a + acute(ccc=230) + cedilla(ccc=202)
/// reorders to cedilla-before-acute, then composes a+cedilla to U+00E1... wait,
/// it composes a+acute -> á (U+00E1) leaving the cedilla. The OTP-canonical
/// NFC result is `[225, 807]` (á + combining cedilla).
/// OTP 29.0.1: `unicode:characters_to_nfc_list([16#61,16#301,16#327])` -> `[225,807]`.
#[test]
fn nfc_reorder_then_compose() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfc_reorder",
        "unicode",
        "characters_to_nfc_list",
        &[cps(&[0x61, 0x301, 0x327])],
        list(&[225, 807]),
    );
}

/// Vietnamese stacked marks compose to a single precomposed codepoint.
/// e + circumflex(ccc=230) + dot-below(ccc=220): the dot-below sorts first
/// (lower ccc), then the whole sequence composes to U+1EC7 (e-circumflex-dot).
/// OTP 29.0.1: `unicode:characters_to_nfc_list([16#65,16#302,16#323])` -> `[7879]`.
#[test]
fn nfc_vietnamese_stacked_marks_compose() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfc_viet",
        "unicode",
        "characters_to_nfc_list",
        &[cps(&[0x65, 0x302, 0x323])],
        list(&[7879]),
    );
}

// ---------------------------------------------------------------------------
// NFD -- canonical decomposition
// ---------------------------------------------------------------------------

/// Precomposed é (U+00E9) decomposes to e + combining acute.
/// OTP 29.0.1: `unicode:characters_to_nfd_list([16#E9])` -> `[101,769]`.
#[test]
fn nfd_list_decomposes_e_acute() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfd_e_acute",
        "unicode",
        "characters_to_nfd_list",
        &[cps(&[0xE9])],
        list(&[101, 769]),
    );
}

/// NFD binary output is the UTF-8 of the decomposed sequence.
/// OTP 29.0.1: `unicode:characters_to_nfd_binary([16#E9])` -> `<<101,204,129>>`.
#[test]
fn nfd_binary_decomposes_e_acute() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfd_bin_e_acute",
        "unicode",
        "characters_to_nfd_binary",
        &[cps(&[0xE9])],
        Expect::Bin(vec![101, 204, 129]),
    );
}

/// Singleton ANGSTROM decomposes (canonically) to A + combining ring above.
/// OTP 29.0.1: `unicode:characters_to_nfd_list([16#212B])` -> `[65,778]`.
#[test]
fn nfd_singleton_angstrom_decomposes() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfd_angstrom",
        "unicode",
        "characters_to_nfd_list",
        &[cps(&[0x212B])],
        list(&[65, 778]),
    );
}

/// Hangul LV syllable GA (U+AC00) decomposes to L + V jamo.
/// OTP 29.0.1: `unicode:characters_to_nfd_list([16#AC00])` -> `[4352,4449]`.
#[test]
fn nfd_hangul_lv_decomposes() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfd_hangul",
        "unicode",
        "characters_to_nfd_list",
        &[cps(&[0xAC00])],
        list(&[4352, 4449]),
    );
}

/// Hangul LVT syllable (U+D4DB) decomposes to L + V + T jamo.
/// OTP 29.0.1: `unicode:characters_to_nfd_list([16#D4DB])` -> `[4369,4465,4534]`.
#[test]
fn nfd_hangul_lvt_decomposes() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfd_hangul_lvt",
        "unicode",
        "characters_to_nfd_list",
        &[cps(&[0xD4DB])],
        list(&[4369, 4465, 4534]),
    );
}

/// Canonical reordering: a + acute(ccc=230) + cedilla(ccc=202) reorders to
/// a + cedilla + acute (lower ccc first), no composition under NFD.
/// OTP 29.0.1: `unicode:characters_to_nfd_list([16#61,16#301,16#327])` -> `[97,807,769]`.
#[test]
fn nfd_canonical_reorder_by_combining_class() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfd_reorder",
        "unicode",
        "characters_to_nfd_list",
        &[cps(&[0x61, 0x301, 0x327])],
        list(&[97, 807, 769]),
    );
}

/// Vietnamese precomposed U+1EC7 decomposes to e + dot-below + circumflex
/// (dot-below ccc=220 sorts before circumflex ccc=230).
/// OTP 29.0.1: `unicode:characters_to_nfd_list([16#1EC7])` -> `[101,803,770]`.
#[test]
fn nfd_vietnamese_stacked_marks_reorder() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfd_viet",
        "unicode",
        "characters_to_nfd_list",
        &[cps(&[0x1EC7])],
        list(&[101, 803, 770]),
    );
}

/// A whole string with several decomposing chars (the UAX#15 worked example
/// from the OTP docs: "abc..åäö").
/// OTP 29.0.1: `unicode:characters_to_nfd_list("abc..åäö")`
///   -> `[97,98,99,46,46,97,778,97,776,111,776]`.
#[test]
fn nfd_string_with_multiple_accents() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfd_abcaao",
        "unicode",
        "characters_to_nfd_list",
        &[cps(&[0x61, 0x62, 0x63, 0x2e, 0x2e, 0xe5, 0xe4, 0xf6])],
        list(&[97, 98, 99, 46, 46, 97, 778, 97, 776, 111, 776]),
    );
}

// ---------------------------------------------------------------------------
// NFKC / NFKD -- compatibility decomposition
// ---------------------------------------------------------------------------

/// NFKC of the fi ligature (U+FB01) is the two-char "fi".
/// OTP 29.0.1: `unicode:characters_to_nfkc_list([16#FB01])` -> `[102,105]`.
#[test]
fn nfkc_fi_ligature_to_fi() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfkc_fi",
        "unicode",
        "characters_to_nfkc_list",
        &[cps(&[0xFB01])],
        list(&[102, 105]),
    );
}

/// NFKC binary form of the fi ligature.
/// OTP 29.0.1: `unicode:characters_to_nfkc_binary([16#FB01])` -> `<<102,105>>`.
#[test]
fn nfkc_binary_fi_ligature() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfkc_bin_fi",
        "unicode",
        "characters_to_nfkc_binary",
        &[cps(&[0xFB01])],
        Expect::Bin(vec![102, 105]),
    );
}

/// NFKD of superscript two (U+00B2) is the digit "2".
/// OTP 29.0.1: `unicode:characters_to_nfkd_list([16#B2])` -> `[50]`.
#[test]
fn nfkd_superscript_two_to_digit() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfkd_sup2",
        "unicode",
        "characters_to_nfkd_list",
        &[cps(&[0xB2])],
        list(&[50]),
    );
}

/// NFKC of FULLWIDTH LATIN CAPITAL A (U+FF21) is "A".
/// OTP 29.0.1: `unicode:characters_to_nfkc_list([16#FF21])` -> `[65]`.
#[test]
fn nfkc_fullwidth_a_to_ascii() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfkc_fullwidthA",
        "unicode",
        "characters_to_nfkc_list",
        &[cps(&[0xFF21])],
        list(&[65]),
    );
}

/// NFKC of ROMAN NUMERAL NINE (U+2168) is the two-char "IX".
/// OTP 29.0.1: `unicode:characters_to_nfkc_list([16#2168])` -> `[73,88]`.
#[test]
fn nfkc_roman_numeral_nine_to_ix() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfkc_romanIX",
        "unicode",
        "characters_to_nfkc_list",
        &[cps(&[0x2168])],
        list(&[73, 88]),
    );
}

/// The long compatibility decomposition: ARABIC LIGATURE SALLALLAHOU ALAYHE
/// WASALLAM (U+FDFA) expands to an 18-codepoint sequence under NFKC.
/// OTP 29.0.1: `length(unicode:characters_to_nfkc_list([16#FDFA]))` -> `18`.
#[test]
fn nfkc_fdfa_long_ligature_expands_to_18() {
    let vm = build_vm();
    let got = vm
        .run_scheduled("unicode", "characters_to_nfkc_list", &[cps(&[0xFDFA])])
        .expect("nfkc FDFA");
    let n = match to_expect(&got) {
        Expect::List(items) => items.len(),
        other => panic!("expected a list, got {other:?}"),
    };
    assert_eq!(n, 18, "U+FDFA NFKC expansion length must match OTP");
}

// ---------------------------------------------------------------------------
// string:to_graphemes -- UAX#29 grapheme cluster breaking
// ---------------------------------------------------------------------------

/// ZWJ emoji sequence (woman + ZWJ + heart) is ONE grapheme cluster.
/// OTP 29.0.1: `string:to_graphemes([16#1F469,16#200D,16#2764])`
///   -> `[[128105,8205,10084]]`.
#[test]
fn to_graphemes_zwj_emoji_is_one_cluster() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "graphemes_zwj",
        "string",
        "to_graphemes",
        &[cps(&[0x1F469, 0x200D, 0x2764])],
        Expect::List(vec![list(&[128105, 8205, 10084])]),
    );
}

/// Two regional indicators form ONE flag grapheme cluster.
/// OTP 29.0.1: `string:to_graphemes([16#1F1F8,16#1F1EA])` -> `[[127480,127466]]`.
#[test]
fn to_graphemes_regional_indicators_form_flag() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "graphemes_flag",
        "string",
        "to_graphemes",
        &[cps(&[0x1F1F8, 0x1F1EA])],
        Expect::List(vec![list(&[127480, 127466])]),
    );
}

/// Combining marks attach to their base: "e-acute x e-acute" graphemes to
/// `[[101,769],120,[101,769]]` -- two combined clusters around a bare 'x'.
/// OTP 29.0.1: `string:to_graphemes([16#65,16#301,16#78,16#65,16#301])`
///   -> `[[101,769],120,[101,769]]`.
#[test]
fn to_graphemes_combining_marks_cluster_with_base() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "graphemes_comb",
        "string",
        "to_graphemes",
        &[cps(&[0x65, 0x301, 0x78, 0x65, 0x301])],
        Expect::List(vec![list(&[101, 769]), Expect::Int(120), list(&[101, 769])]),
    );
}

// ---------------------------------------------------------------------------
// string:equal/4 -- normalization-aware comparison
// ---------------------------------------------------------------------------

/// é (precomposed) and "e + combining acute" are equal under NFC normalization.
/// OTP 29.0.1: `string:equal([16#E9],[16#65,16#301],false,nfc)` -> `true`.
#[test]
fn equal_nfc_precomposed_matches_decomposed() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "equal_nfc",
        "string",
        "equal",
        &[
            cps(&[0xE9]),
            cps(&[0x65, 0x301]),
            atom("false"),
            atom("nfc"),
        ],
        expect_atom("true"),
    );
}

/// The same pair under NFD normalization is also equal.
/// OTP 29.0.1: `string:equal([16#E9],[16#65,16#301],false,nfd)` -> `true`.
#[test]
fn equal_nfd_precomposed_matches_decomposed() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "equal_nfd",
        "string",
        "equal",
        &[
            cps(&[0xE9]),
            cps(&[0x65, 0x301]),
            atom("false"),
            atom("nfd"),
        ],
        expect_atom("true"),
    );
}

/// Without normalization the same pair is NOT equal (the baseline contrast).
/// OTP 29.0.1: `string:equal([16#E9],[16#65,16#301])` -> `false`.
#[test]
fn equal_plain_precomposed_differs_from_decomposed() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "equal_plain",
        "string",
        "equal",
        &[cps(&[0xE9]), cps(&[0x65, 0x301])],
        expect_atom("false"),
    );
}
