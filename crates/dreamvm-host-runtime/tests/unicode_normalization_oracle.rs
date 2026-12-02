//! Unicode normalization differential oracle (ADR 0008).
//!
//! Drives DREAM through the `unicode` / `unicode_util` / `string`
//! normalization surface and asserts byte/codepoint-exact equality with
//! pinned OTP (Unicode 17.0 -- `unicode_util:spec_version()` is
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
//! # Why `run_scheduled`, not `VmIsolate::call`
//!
//! These functions are implemented in OTP's loaded `unicode.beam` /
//! `unicode_util.beam` bytecode (DREAM runs OTP's real generated tables, not a
//! Rust reimplementation). `unicode:characters_to_nfc_list/1` cross-module
//! calls `unicode_util:nfc/1` and `lists:reverse/2`, so the chain needs a
//! live scheduler context (a populated cross-module module_table). The
//! convenience `VmIsolate::call` entry runs a single function body with no
//! `proc_ctx`, so a cross-module call into another loaded *user-module* body
//! cannot resolve there -- `run_scheduled` is the production-faithful path.
//!
//! ADR 0008: real `.beam` fixtures, no mocks.

#![cfg(feature = "beam-std")]

use dreamvm_host_runtime::core_vm::VmIsolate;
use erly_etf::Term;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

// ---------------------------------------------------------------------------
// Fixture boot
// ---------------------------------------------------------------------------

/// Boot a VM with the unicode normalization stack loaded (dependency order):
/// `lists`/`maps`/`binary` (callees of the unicode modules), then
/// `unicode_util` (the table + algorithm core), `unicode` (the chardata
/// wrappers), `string` (to_graphemes / equal), `proplists` (string callee).
type TestVm = std::cell::RefCell<VmIsolate>;

fn build_vm() -> TestVm {
    let mut vm = VmIsolate::new();
    for name in [
        "lists",
        "maps",
        "binary",
        "unicode_util",
        "unicode",
        "string",
        "proplists",
    ] {
        let bytes = dreamvm_test_support::fixtures::otp_fixture_bytes(name)
            .unwrap_or_else(|| panic!("otp/{name} fixture present"));
        vm.load_bytes(bytes, name)
            .unwrap_or_else(|e| panic!("otp/{name} must load: {e:?}"));
    }
    std::cell::RefCell::new(vm)
}

// ---------------------------------------------------------------------------
// Term builders + structural comparison
// ---------------------------------------------------------------------------

/// Build portable proper-list input from a slice of codepoints.
fn cps(slice: &[i64]) -> Term {
    Term::List {
        elements: slice
            .iter()
            .map(|&c| Term::Integer(i32::try_from(c).expect("codepoint fits ETF integer")))
            .collect(),
        tail: Box::new(Term::Nil),
    }
}

fn atom(s: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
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
fn to_expect(t: &EtfTerm) -> Expect {
    match t {
        EtfTerm::SmallInteger(n) => Expect::Int(i64::from(*n)),
        EtfTerm::Integer(n) => Expect::Int(i64::from(*n)),
        EtfTerm::Atom(a) => Expect::Atom(a.as_str().to_owned()),
        EtfTerm::Binary(b) => Expect::Bin(b.to_vec()),
        EtfTerm::Nil => Expect::List(Vec::new()),
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => {
            Expect::List(elements.iter().map(to_expect).collect())
        }
        other => panic!("unexpected term shape in normalization oracle: {other:?}"),
    }
}

fn run_terms(vm: &TestVm, module: &str, function: &str, args: &[Term]) -> Result<EtfTerm, String> {
    selected_value::run_etf(&mut vm.borrow_mut(), module, function, args)
        .map(selected_value::into_etf)
}

/// Run an MFA through the scheduler and assert the result matches the OTP
/// golden `expected`. `label` names the case in the failure message.
fn assert_norm(vm: &TestVm, label: &str, m: &str, f: &str, args: &[Term], expected: Expect) {
    let got =
        run_terms(vm, m, f, args).unwrap_or_else(|e| panic!("[{label}] {m}:{f} raised: {e:?}"));
    let got_e = to_expect(&got);
    assert_eq!(
        got_e, expected,
        "[{label}] {m}:{f} diverged from the pinned OTP (Unicode 17.0)"
    );
}

fn list(items: &[i64]) -> Expect {
    Expect::List(items.iter().map(|&i| Expect::Int(i)).collect())
}

// ---------------------------------------------------------------------------
// spec_version -- the table version DREAM must match
// ---------------------------------------------------------------------------

/// `unicode_util:spec_version()` is `{17,0}` on OTP 29.0.5 (Unicode 17.0).
/// A bump here means the committed `unicode_util.beam` fixture drifted from
/// the pinned OTP; regenerate fixtures and re-verify every case below.
///
/// The pinned OTP: `unicode_util:spec_version()` -> `{17,0}`.
#[test]
fn spec_version_is_unicode_17_0() {
    let vm = build_vm();
    let got = run_terms(&vm, "unicode_util", "spec_version", &[]).expect("spec_version/0");
    match &got {
        EtfTerm::Tuple(e) if e.len() == 2 => {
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
/// The pinned OTP: `unicode:characters_to_nfc_list([16#65,16#301])` -> `[233]`.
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
/// The pinned OTP: `unicode:characters_to_nfc_binary([16#65,16#301])` -> `<<195,169>>`.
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
/// The pinned OTP: `unicode:characters_to_nfc_binary(<<16#65,16#CC,16#81>>)` -> `<<195,169>>`.
#[test]
fn nfc_binary_from_utf8_binary_input() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfc_bin_input",
        "unicode",
        "characters_to_nfc_binary",
        &[Term::Binary(vec![0x65, 0xCC, 0x81])],
        Expect::Bin(vec![195, 169]),
    );
}

/// Singleton: ANGSTROM SIGN (U+212B) composes to A-with-ring-above (U+00C5).
/// The pinned OTP: `unicode:characters_to_nfc_list([16#212B])` -> `[197]`.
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
/// The pinned OTP: `unicode:characters_to_nfc_list([16#1100,16#1161])` -> `[44032]`.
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
/// The pinned OTP: `unicode:characters_to_nfc_list([16#61,16#301,16#327])` -> `[225,807]`.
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
/// The pinned OTP: `unicode:characters_to_nfc_list([16#65,16#302,16#323])` -> `[7879]`.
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
/// The pinned OTP: `unicode:characters_to_nfd_list([16#E9])` -> `[101,769]`.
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
/// The pinned OTP: `unicode:characters_to_nfd_binary([16#E9])` -> `<<101,204,129>>`.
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
/// The pinned OTP: `unicode:characters_to_nfd_list([16#212B])` -> `[65,778]`.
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
/// The pinned OTP: `unicode:characters_to_nfd_list([16#AC00])` -> `[4352,4449]`.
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
/// The pinned OTP: `unicode:characters_to_nfd_list([16#D4DB])` -> `[4369,4465,4534]`.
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
/// The pinned OTP: `unicode:characters_to_nfd_list([16#61,16#301,16#327])` -> `[97,807,769]`.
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
/// The pinned OTP: `unicode:characters_to_nfd_list([16#1EC7])` -> `[101,803,770]`.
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
/// OTP 29.0.5: `unicode:characters_to_nfd_list("abc..åäö")`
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
/// The pinned OTP: `unicode:characters_to_nfkc_list([16#FB01])` -> `[102,105]`.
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
/// The pinned OTP: `unicode:characters_to_nfkc_binary([16#FB01])` -> `<<102,105>>`.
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
/// The pinned OTP: `unicode:characters_to_nfkd_list([16#B2])` -> `[50]`.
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
/// The pinned OTP: `unicode:characters_to_nfkc_list([16#FF21])` -> `[65]`.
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
/// The pinned OTP: `unicode:characters_to_nfkc_list([16#2168])` -> `[73,88]`.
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
/// The pinned OTP: `length(unicode:characters_to_nfkc_list([16#FDFA]))` -> `18`.
#[test]
fn nfkc_fdfa_long_ligature_expands_to_18() {
    let vm = build_vm();
    let got =
        run_terms(&vm, "unicode", "characters_to_nfkc_list", &[cps(&[0xFDFA])]).expect("nfkc FDFA");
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
/// OTP 29.0.5: `string:to_graphemes([16#1F469,16#200D,16#2764])`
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
/// The pinned OTP: `string:to_graphemes([16#1F1F8,16#1F1EA])` -> `[[127480,127466]]`.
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
/// OTP 29.0.5: `string:to_graphemes([16#65,16#301,16#78,16#65,16#301])`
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
/// The pinned OTP: `string:equal([16#E9],[16#65,16#301],false,nfc)` -> `true`.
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
/// The pinned OTP: `string:equal([16#E9],[16#65,16#301],false,nfd)` -> `true`.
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
/// The pinned OTP: `string:equal([16#E9],[16#65,16#301])` -> `false`.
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

// ---------------------------------------------------------------------------
// Composition exclusions -- decompose but must NOT recompose under NFC
// ---------------------------------------------------------------------------
//
// These codepoints have a canonical decomposition yet appear in the Unicode
// CompositionExclusions list (or are non-starter / script-specific exclusions),
// so the NFC of the precomposed form is the *decomposed* sequence, not the
// original. A composer that recomposes them is wrong. All golden values were
// captured from OTP 29.0.5 (Unicode 17.0) via the oracle escript.

/// U+0958 DEVANAGARI LETTER QA is a composition exclusion: its NFC is QA's
/// decomposition (U+0915 KA + U+093C NUKTA), it does NOT recompose to U+0958.
/// OTP 29.0.5: `characters_to_nfc_list([16#958])` -> `[2325,2364]`.
#[test]
fn nfc_composition_exclusion_devanagari_qa_stays_decomposed() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "excl_qa",
        "unicode",
        "characters_to_nfc_list",
        &[cps(&[0x958])],
        list(&[2325, 2364]),
    );
}

/// U+09DC BENGALI LETTER RRA is a composition exclusion; NFC stays decomposed
/// to U+09A1 + U+09BC.
/// OTP 29.0.5: `characters_to_nfc_list([16#9DC])` -> `[2465,2492]`.
#[test]
fn nfc_composition_exclusion_bengali_rra_stays_decomposed() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "excl_rra",
        "unicode",
        "characters_to_nfc_list",
        &[cps(&[0x9DC])],
        list(&[2465, 2492]),
    );
}

/// U+2ADC FORKING is a SINGLETON composition exclusion: it decomposes to
/// U+2ADD + U+0338 (combining long solidus overlay) and must not recompose.
/// OTP 29.0.5: `characters_to_nfc_list([16#2ADC])` -> `[10973,824]`.
#[test]
fn nfc_singleton_exclusion_forking_stays_decomposed() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "excl_forking",
        "unicode",
        "characters_to_nfc_list",
        &[cps(&[0x2ADC])],
        list(&[10973, 824]),
    );
}

// ---------------------------------------------------------------------------
// Canonical ordering -- multi-mark reordering and same-class stability
// ---------------------------------------------------------------------------

/// Multiple combining marks on one base reorder by canonical combining class
/// (UAX#15 D109). Source `a`, comma-above-right (ccc=232), grave (ccc=230),
/// Hebrew zinor (ccc=220), grave (ccc=230), `b`: NFD sorts the marks ascending
/// by ccc (zinor first), keeping equal-ccc marks in their input order.
/// OTP 29.0.5: `characters_to_nfd_list([16#61,16#315,16#300,16#5AE,16#300,16#62])`
/// is `[97,1454,768,768,789,98]`.
#[test]
fn nfd_multi_mark_canonical_reorder_mixed_classes() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "reorder_mixed",
        "unicode",
        "characters_to_nfd_list",
        &[cps(&[0x61, 0x315, 0x300, 0x5AE, 0x300, 0x62])],
        list(&[97, 1454, 768, 768, 789, 98]),
    );
}

/// Stability of equal-class marks: three marks all ccc=230 (grave, acute,
/// circumflex) must NOT be reordered -- canonical ordering is stable for equal
/// classes. NFC composes a+grave to a-grave (U+00E0) and leaves the rest.
/// OTP 29.0.5: `characters_to_nfc_list([16#61,16#300,16#301,16#302])`
///   -> `[224,769,770]`.
#[test]
fn nfc_equal_class_marks_keep_input_order() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "reorder_stable",
        "unicode",
        "characters_to_nfc_list",
        &[cps(&[0x61, 0x300, 0x301, 0x302])],
        list(&[224, 769, 770]),
    );
}

// ---------------------------------------------------------------------------
// unicode_util direct surface -- gc / cp / is_whitespace / case mapping
// ---------------------------------------------------------------------------

/// Drive an iterator-style `unicode_util` function (`gc`/`cp`) to exhaustion.
/// Each step returns `[]`, `{Elem, Rest}`, or `[Elem | Rest]`; flatten every
/// `Elem` into a codepoint group.
fn drive_iter(vm: &TestVm, func: &str, s: Term) -> Vec<Vec<i64>> {
    let mut clusters = Vec::new();
    let mut s = s;
    loop {
        let mut r = selected_value::into_etf(
            selected_value::run_etf(&mut vm.borrow_mut(), "unicode_util", func, &[s.clone()])
                .unwrap_or_else(|e| panic!("unicode_util:{func} raised: {e:?}")),
        );
        match &mut r {
            EtfTerm::Nil => return clusters,
            EtfTerm::List { elements, tail } if !elements.is_empty() => {
                let elem = elements.remove(0);
                clusters.push(flatten_cps(&elem));
                let tail = std::mem::replace(tail, Box::new(EtfTerm::Nil));
                s = if elements.is_empty() {
                    *tail
                } else {
                    EtfTerm::List {
                        elements: std::mem::take(elements),
                        tail,
                    }
                };
            }
            EtfTerm::Tuple(e) if e.len() == 2 => {
                clusters.push(flatten_cps(&e[0]));
                s = e[1].clone();
            }
            other => panic!("unicode_util:{func} unexpected iter shape: {other:?}"),
        }
    }
}

/// Flatten chardata (int cons / nested lists / utf-8 binaries) into codepoints.
fn flatten_cps(t: &EtfTerm) -> Vec<i64> {
    fn go(t: &EtfTerm, out: &mut Vec<i64>) {
        match t {
            EtfTerm::Nil => {}
            EtfTerm::SmallInteger(n) => out.push(i64::from(*n)),
            EtfTerm::Integer(n) => out.push(i64::from(*n)),
            EtfTerm::Binary(b) => {
                let s = std::str::from_utf8(b).expect("utf-8 chardata");
                out.extend(s.chars().map(|c| c as i64));
            }
            EtfTerm::List { elements, tail } => {
                for element in elements {
                    go(element, out);
                }
                go(tail, out);
            }
            other => panic!("flatten: unexpected term {other:?}"),
        }
    }
    let mut out = Vec::new();
    go(t, &mut out);
    out
}

/// Build a UTF-8 binary from codepoints.
fn utf8_bin(slice: &[i64]) -> Term {
    let mut v = Vec::new();
    for &c in slice {
        let ch = char::from_u32(c as u32).expect("valid codepoint");
        let mut buf = [0u8; 4];
        v.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    }
    Term::Binary(v)
}

/// `unicode_util:gc/1` extended grapheme clustering. CRLF is one cluster; a
/// trailing 'A' is its own. Combining marks attach to their base.
/// OTP 29.0.5: stepping `gc` over `[13,10,65,768,768,66]` yields clusters
///   `[[13,10],[65,768,768],[66]]`.
#[test]
fn gc_clusters_crlf_and_combining_marks() {
    let vm = build_vm();
    let got = drive_iter(&vm, "gc", cps(&[0x0D, 0x0A, 0x41, 0x300, 0x300, 0x42]));
    assert_eq!(
        got,
        vec![vec![13, 10], vec![65, 768, 768], vec![66]],
        "gc clustering diverged from the pinned OTP"
    );
}

/// `unicode_util:cp/1` codepoint iterator over a UTF-8 binary returns the
/// codepoints one at a time, recombining multi-byte sequences.
/// The pinned OTP: stepping `cp` over the UTF-8 of `[65,233,128105,20013]`
///   recovers `[65,233,128105,20013]`.
#[test]
fn cp_iterates_utf8_binary_codepoints() {
    let vm = build_vm();
    let got: Vec<i64> = drive_iter(&vm, "cp", utf8_bin(&[0x41, 0xE9, 0x1F469, 0x4E2D]))
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(
        got,
        vec![65, 233, 128105, 20013],
        "cp diverged from the pinned OTP"
    );
}

/// `unicode_util:is_whitespace/1` on a bare codepoint. Pins the UAX boundary:
/// the various Unicode space separators are whitespace; ZERO WIDTH SPACE
/// (U+200B) and a letter are not.
/// OTP 29.0.5: `is_whitespace(32|160|5760|12288)` -> `true`;
///   `is_whitespace(65|16#200B)` -> `false`.
#[test]
fn is_whitespace_codepoint_boundary() {
    let vm = build_vm();
    for (cp, expect) in [
        (0x20, true),
        (0xA0, true),
        (0x1680, true),
        (0x3000, true),
        (0x41, false),
        (0x200B, false),
    ] {
        let got = run_terms(&vm, "unicode_util", "is_whitespace", &[Term::Integer(cp)])
            .unwrap_or_else(|e| panic!("is_whitespace({cp:#x}) raised: {e:?}"));
        let got = to_expect(&got);
        assert_eq!(
            got,
            Expect::Atom(if expect { "true" } else { "false" }.to_owned()),
            "is_whitespace({cp:#x}) diverged from the pinned OTP"
        );
    }
}

/// `unicode_util:uppercase/1` full case mapping: U+00DF sharp s uppercases to
/// "SS" (a one-to-two expansion), and the fi ligature U+FB01 to "FI".
/// OTP 29.0.5: `uppercase([16#DF])` -> `"SS"`; `uppercase([16#FB01])` -> `"FI"`.
#[test]
fn uppercase_full_mapping_expansions() {
    let vm = build_vm();
    let got = flatten_cps(
        &run_terms(&vm, "unicode_util", "uppercase", &[cps(&[0xDF])]).expect("uppercase sharp-s"),
    );
    assert_eq!(got, vec![83, 83], "uppercase(sharp-s) diverged from OTP");

    let got = flatten_cps(
        &run_terms(&vm, "unicode_util", "uppercase", &[cps(&[0xFB01])]).expect("uppercase fi"),
    );
    assert_eq!(
        got,
        vec![70, 73],
        "uppercase(fi-ligature) diverged from OTP"
    );
}

/// `unicode_util:titlecase/1` of the Greek small letter with PROSGEGRAMMENI
/// (U+1F88) titlecases to U+1F88 (its own titlecase, distinct from the
/// uppercase U+1F08 U+0399), exercising the titlecase-specific table.
/// OTP 29.0.5: `titlecase([16#1F88])` -> `[8072]`.
#[test]
fn titlecase_uses_title_specific_mapping() {
    let vm = build_vm();
    let got = flatten_cps(
        &run_terms(&vm, "unicode_util", "titlecase", &[cps(&[0x1F88])])
            .expect("titlecase prosgegrammeni"),
    );
    assert_eq!(got, vec![8072], "titlecase diverged from the pinned OTP");
}

/// `unicode_util:casefold/1` of the fi ligature folds to "fi" and the
/// capital sharp s (U+1E9E) folds to "ss" -- caseless matching normalization.
/// OTP 29.0.5: `casefold([16#FB01])` -> `[102,105]`;
///   `casefold([16#1E9E])` -> `[115,115]`.
#[test]
fn casefold_folds_ligature_and_capital_sharp_s() {
    let vm = build_vm();
    let got = flatten_cps(
        &run_terms(&vm, "unicode_util", "casefold", &[cps(&[0xFB01])]).expect("casefold fi"),
    );
    assert_eq!(got, vec![102, 105], "casefold(fi) diverged from OTP");

    let got = flatten_cps(
        &run_terms(&vm, "unicode_util", "casefold", &[cps(&[0x1E9E])])
            .expect("casefold capital sharp-s"),
    );
    assert_eq!(
        got,
        vec![115, 115],
        "casefold(capital-sharp-s) diverged from OTP"
    );
}

// ---------------------------------------------------------------------------
// NFKC/NFKD additional compatibility cases
// ---------------------------------------------------------------------------

/// NFKC of ff ligature (U+FB00) decomposes to "ff".
/// The pinned OTP: `unicode:characters_to_nfkc_list([16#FB00])` -> `[102,102]`.
#[test]
fn nfkc_ff_ligature_to_ff() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfkc_ff",
        "unicode",
        "characters_to_nfkc_list",
        &[cps(&[0xFB00])],
        list(&[102, 102]),
    );
}

/// NFKC of ffl ligature (U+FB03) decomposes to "ffl".
/// The pinned OTP: `unicode:characters_to_nfkc_list([16#FB03])` -> `[102,102,105]`.
#[test]
fn nfkc_ffl_ligature_to_ffl() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfkc_ffl",
        "unicode",
        "characters_to_nfkc_list",
        &[cps(&[0xFB03])],
        list(&[102, 102, 105]),
    );
}

/// NFKD of O with double acute (U+0150): compatibility decomposition yields
/// O (U+004F) + combining double acute (U+030B, ccc=230).
/// The pinned OTP: `unicode:characters_to_nfkd_list([16#0150])` -> `[79,779]`.
#[test]
fn nfkd_o_double_acute_decomposes() {
    let vm = build_vm();
    assert_norm(
        &vm,
        "nfkd_o_dbl_acute",
        "unicode",
        "characters_to_nfkd_list",
        &[cps(&[0x0150])],
        list(&[79, 779]),
    );
}

// ---------------------------------------------------------------------------
// unicode:bom_to_encoding/1 and encoding_to_bom/1
// ---------------------------------------------------------------------------
//
// Pure-Erlang functions in the loaded `unicode.beam`; driven via
// `run_scheduled` which enters the bytecode directly (no BIF shadowing
// involved -- the C BIF table does not export these).
//
// OTP 29.0.5 source: `lib/stdlib/src/unicode.erl` `bom_to_encoding/1` and
// `encoding_to_bom/1`.

/// UTF-8 BOM: `<<239,187,191>>` -> `{utf8, 3}`.
/// The pinned OTP: `unicode:bom_to_encoding(<<239,187,191>>)` -> `{utf8,3}`.
#[test]
fn bom_to_encoding_utf8_bom() {
    let vm = build_vm();
    let got = run_terms(
        &vm,
        "unicode",
        "bom_to_encoding",
        &[Term::Binary(vec![239, 187, 191])],
    )
    .expect("bom_to_encoding utf8 BOM");
    match &got {
        EtfTerm::Tuple(e) if e.len() == 2 => {
            assert_eq!(to_expect(&e[0]), Expect::Atom("utf8".to_owned()));
            assert_eq!(to_expect(&e[1]), Expect::Int(3));
        }
        other => panic!("bom_to_encoding utf8: expected {{utf8,3}}, got {other:?}"),
    }
}

/// UTF-32 big-endian BOM: `<<0,0,254,255>>` -> `{{utf32,big}, 4}`.
/// The pinned OTP: `unicode:bom_to_encoding(<<0,0,254,255>>)` -> `{{utf32,big},4}`.
#[test]
fn bom_to_encoding_utf32_be() {
    let vm = build_vm();
    let got = run_terms(
        &vm,
        "unicode",
        "bom_to_encoding",
        &[Term::Binary(vec![0, 0, 254, 255])],
    )
    .expect("bom_to_encoding utf32-be");
    match &got {
        EtfTerm::Tuple(e) if e.len() == 2 => {
            // Inner tuple: {utf32, big}
            match &e[0] {
                EtfTerm::Tuple(inner) if inner.len() == 2 => {
                    assert_eq!(to_expect(&inner[0]), Expect::Atom("utf32".to_owned()));
                    assert_eq!(to_expect(&inner[1]), Expect::Atom("big".to_owned()));
                }
                other => {
                    panic!("bom_to_encoding utf32-be inner: expected {{utf32,big}}, got {other:?}")
                }
            }
            assert_eq!(to_expect(&e[1]), Expect::Int(4));
        }
        other => panic!("bom_to_encoding utf32-be: expected 2-tuple, got {other:?}"),
    }
}

/// UTF-32 little-endian BOM: `<<255,254,0,0>>` -> `{{utf32,little}, 4}`.
/// The pinned OTP: `unicode:bom_to_encoding(<<255,254,0,0>>)` -> `{{utf32,little},4}`.
#[test]
fn bom_to_encoding_utf32_le() {
    let vm = build_vm();
    let got = run_terms(
        &vm,
        "unicode",
        "bom_to_encoding",
        &[Term::Binary(vec![255, 254, 0, 0])],
    )
    .expect("bom_to_encoding utf32-le");
    match &got {
        EtfTerm::Tuple(e) if e.len() == 2 => {
            match &e[0] {
                EtfTerm::Tuple(inner) if inner.len() == 2 => {
                    assert_eq!(to_expect(&inner[0]), Expect::Atom("utf32".to_owned()));
                    assert_eq!(to_expect(&inner[1]), Expect::Atom("little".to_owned()));
                }
                other => panic!(
                    "bom_to_encoding utf32-le inner: expected {{utf32,little}}, got {other:?}"
                ),
            }
            assert_eq!(to_expect(&e[1]), Expect::Int(4));
        }
        other => panic!("bom_to_encoding utf32-le: expected 2-tuple, got {other:?}"),
    }
}

/// UTF-16 big-endian BOM: `<<254,255>>` -> `{{utf16,big}, 2}`.
/// The pinned OTP: `unicode:bom_to_encoding(<<254,255>>)` -> `{{utf16,big},2}`.
#[test]
fn bom_to_encoding_utf16_be() {
    let vm = build_vm();
    let got = run_terms(
        &vm,
        "unicode",
        "bom_to_encoding",
        &[Term::Binary(vec![254, 255])],
    )
    .expect("bom_to_encoding utf16-be");
    match &got {
        EtfTerm::Tuple(e) if e.len() == 2 => {
            match &e[0] {
                EtfTerm::Tuple(inner) if inner.len() == 2 => {
                    assert_eq!(to_expect(&inner[0]), Expect::Atom("utf16".to_owned()));
                    assert_eq!(to_expect(&inner[1]), Expect::Atom("big".to_owned()));
                }
                other => {
                    panic!("bom_to_encoding utf16-be inner: expected {{utf16,big}}, got {other:?}")
                }
            }
            assert_eq!(to_expect(&e[1]), Expect::Int(2));
        }
        other => panic!("bom_to_encoding utf16-be: expected 2-tuple, got {other:?}"),
    }
}

/// UTF-16 little-endian BOM: `<<255,254>>` -> `{{utf16,little}, 2}`.
/// The pinned OTP: `unicode:bom_to_encoding(<<255,254>>)` -> `{{utf16,little},2}`.
#[test]
fn bom_to_encoding_utf16_le() {
    let vm = build_vm();
    let got = run_terms(
        &vm,
        "unicode",
        "bom_to_encoding",
        &[Term::Binary(vec![255, 254])],
    )
    .expect("bom_to_encoding utf16-le");
    match &got {
        EtfTerm::Tuple(e) if e.len() == 2 => {
            match &e[0] {
                EtfTerm::Tuple(inner) if inner.len() == 2 => {
                    assert_eq!(to_expect(&inner[0]), Expect::Atom("utf16".to_owned()));
                    assert_eq!(to_expect(&inner[1]), Expect::Atom("little".to_owned()));
                }
                other => panic!(
                    "bom_to_encoding utf16-le inner: expected {{utf16,little}}, got {other:?}"
                ),
            }
            assert_eq!(to_expect(&e[1]), Expect::Int(2));
        }
        other => panic!("bom_to_encoding utf16-le: expected 2-tuple, got {other:?}"),
    }
}

/// No BOM: `<<65,66,67>>` -> `{latin1, 0}`.
/// The pinned OTP: `unicode:bom_to_encoding(<<"ABC">>)` -> `{latin1,0}`.
#[test]
fn bom_to_encoding_no_bom_returns_latin1_zero() {
    let vm = build_vm();
    let got = run_terms(
        &vm,
        "unicode",
        "bom_to_encoding",
        &[Term::Binary(b"ABC".to_vec())],
    )
    .expect("bom_to_encoding no bom");
    match &got {
        EtfTerm::Tuple(e) if e.len() == 2 => {
            assert_eq!(to_expect(&e[0]), Expect::Atom("latin1".to_owned()));
            assert_eq!(to_expect(&e[1]), Expect::Int(0));
        }
        other => panic!("bom_to_encoding no-bom: expected {{latin1,0}}, got {other:?}"),
    }
}

/// Empty binary: `<<>>` -> `{latin1, 0}`.
/// The pinned OTP: `unicode:bom_to_encoding(<<>>)` -> `{latin1,0}`.
#[test]
fn bom_to_encoding_empty_returns_latin1_zero() {
    let vm = build_vm();
    let got = run_terms(&vm, "unicode", "bom_to_encoding", &[Term::Binary(vec![])])
        .expect("bom_to_encoding empty");
    match &got {
        EtfTerm::Tuple(e) if e.len() == 2 => {
            assert_eq!(to_expect(&e[0]), Expect::Atom("latin1".to_owned()));
            assert_eq!(to_expect(&e[1]), Expect::Int(0));
        }
        other => panic!("bom_to_encoding empty: expected {{latin1,0}}, got {other:?}"),
    }
}

/// `encoding_to_bom/1` for all standard encodings.
///
/// The pinned OTP:
///   `encoding_to_bom(utf8)` -> `<<239,187,191>>`
///   `encoding_to_bom(unicode)` -> `<<239,187,191>>`
///   `encoding_to_bom(utf16)` -> `<<254,255>>`
///   `encoding_to_bom({utf16,big})` -> `<<254,255>>`
///   `encoding_to_bom({utf16,little})` -> `<<255,254>>`
///   `encoding_to_bom(utf32)` -> `<<0,0,254,255>>`
///   `encoding_to_bom({utf32,big})` -> `<<0,0,254,255>>`
///   `encoding_to_bom({utf32,little})` -> `<<255,254,0,0>>`
///   `encoding_to_bom(latin1)` -> `<<>>`
#[test]
fn encoding_to_bom_all_encodings() {
    let vm = build_vm();
    fn atom(s: &str) -> Term {
        Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"))
    }
    fn enc_tuple(tag: &str, end: &str) -> Term {
        Term::Tuple(vec![atom(tag), atom(end)])
    }

    let cases: &[(&str, Term, &[u8])] = &[
        ("utf8", atom("utf8"), &[239, 187, 191]),
        ("unicode", atom("unicode"), &[239, 187, 191]),
        ("utf16", atom("utf16"), &[254, 255]),
        ("utf16-big", enc_tuple("utf16", "big"), &[254, 255]),
        ("utf16-little", enc_tuple("utf16", "little"), &[255, 254]),
        ("utf32", atom("utf32"), &[0, 0, 254, 255]),
        ("utf32-big", enc_tuple("utf32", "big"), &[0, 0, 254, 255]),
        (
            "utf32-little",
            enc_tuple("utf32", "little"),
            &[255, 254, 0, 0],
        ),
        ("latin1", atom("latin1"), &[]),
    ];

    for (label, enc_term, expected_bytes) in cases {
        let got = run_terms(
            &vm,
            "unicode",
            "encoding_to_bom",
            std::slice::from_ref(enc_term),
        )
        .unwrap_or_else(|e| panic!("encoding_to_bom({label}) raised: {e:?}"));
        assert_eq!(
            to_expect(&got),
            Expect::Bin(expected_bytes.to_vec()),
            "encoding_to_bom({label}) diverged from the pinned OTP"
        );
    }
}

// ---------------------------------------------------------------------------
// unicode_util:is_whitespace/1 -- full whitespace category matrix
// ---------------------------------------------------------------------------

/// Extended `unicode_util:is_whitespace/1` matrix covering all the Unicode
/// whitespace categories.
///
/// The pinned OTP (Unicode 17.0): codepoints in categories Zs/Zl/Zp plus ASCII
/// control whitespace (0009-000D) and NEL (0085) are whitespace. FEFF (BOM /
/// ZWNBSP) and ZWSP (200B) are NOT whitespace even though they are
/// space-adjacent in tables.
///
/// OTP probe: `unicode_util:is_whitespace(CP)` for each codepoint below.
#[test]
fn is_whitespace_extended_matrix() {
    let vm = build_vm();
    let cases: &[(i64, bool)] = &[
        (0x0009, true),  // HT
        (0x000A, true),  // LF
        (0x000B, true),  // VT
        (0x000C, true),  // FF
        (0x000D, true),  // CR
        (0x0020, true),  // SPACE
        (0x0085, true),  // NEL
        (0x00A0, true),  // NO-BREAK SPACE
        (0x1680, true),  // OGHAM SPACE MARK
        (0x2000, true),  // EN QUAD
        (0x2001, true),  // EM QUAD
        (0x2002, true),  // EN SPACE
        (0x2003, true),  // EM SPACE
        (0x2028, true),  // LINE SEPARATOR
        (0x2029, true),  // PARAGRAPH SEPARATOR
        (0x202F, true),  // NARROW NO-BREAK SPACE
        (0x205F, true),  // MEDIUM MATHEMATICAL SPACE
        (0x3000, true),  // IDEOGRAPHIC SPACE
        (0xFEFF, false), // BOM / ZERO WIDTH NO-BREAK SPACE -- NOT whitespace
        (0x200B, false), // ZERO WIDTH SPACE -- NOT whitespace
        (0x0041, false), // LATIN CAPITAL LETTER A
    ];
    for &(cp, expected) in cases {
        let got = run_terms(
            &vm,
            "unicode_util",
            "is_whitespace",
            &[Term::Integer(
                i32::try_from(cp).expect("codepoint fits ETF integer"),
            )],
        )
        .unwrap_or_else(|e| panic!("is_whitespace({cp:#x}) raised: {e:?}"));
        let got_bool = matches!(to_expect(&got), Expect::Atom(ref s) if s == "true");
        assert_eq!(
            got_bool, expected,
            "is_whitespace({cp:#x}) diverged from the pinned OTP (expected {expected})"
        );
    }
}

// ---------------------------------------------------------------------------
// unicode_util:uppercase/lowercase -- Greek sigma context
// ---------------------------------------------------------------------------

/// Greek lowercase sigma (U+03C3) uppercases to uppercase sigma (U+03A3 = 931).
/// Final sigma (U+03C2) also uppercases to U+03A3 (no context sensitivity in
/// `unicode_util:uppercase/1`; context mapping is caller's responsibility).
/// OTP 29.0.5: `uppercase([16#03C3])` -> `[931]`;
///   `uppercase([16#03C2])` -> `[931]`.
#[test]
fn uppercase_greek_sigma_variants() {
    let vm = build_vm();
    let got = flatten_cps(
        &run_terms(&vm, "unicode_util", "uppercase", &[cps(&[0x03C3])]).expect("uppercase sigma"),
    );
    assert_eq!(got, vec![931], "uppercase(sigma U+03C3) diverged from OTP");

    let got = flatten_cps(
        &run_terms(&vm, "unicode_util", "uppercase", &[cps(&[0x03C2])])
            .expect("uppercase final-sigma"),
    );
    assert_eq!(
        got,
        vec![931],
        "uppercase(final-sigma U+03C2) diverged from OTP"
    );
}

/// Greek uppercase sigma (U+03A3 = 931) lowercases to lowercase sigma (U+03C3 = 963).
/// OTP 29.0.5: `lowercase([16#03A3])` -> `[963]`.
#[test]
fn lowercase_greek_capital_sigma() {
    let vm = build_vm();
    let got = flatten_cps(
        &run_terms(&vm, "unicode_util", "lowercase", &[cps(&[0x03A3])]).expect("lowercase SIGMA"),
    );
    assert_eq!(got, vec![963], "lowercase(SIGMA U+03A3) diverged from OTP");
}

/// Casefold of uppercase sigma -> lowercase sigma (not final sigma).
/// OTP 29.0.5: `casefold([16#03A3])` -> `[963]`.
#[test]
fn casefold_uppercase_sigma_to_lowercase() {
    let vm = build_vm();
    let got = flatten_cps(
        &run_terms(&vm, "unicode_util", "casefold", &[cps(&[0x03A3])]).expect("casefold SIGMA"),
    );
    assert_eq!(
        got,
        vec![963],
        "casefold(SIGMA U+03A3) diverged from OTP: must fold to lowercase sigma, not final"
    );
}
