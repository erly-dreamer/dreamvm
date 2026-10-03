//! Differential oracle for the Unicode-aware (post-OTP-20, grapheme-cluster)
//! `string` module surface, run as real OTP stdlib bytecode on DREAM.
//!
//! The `string` module is pure-Erlang stdlib; the only native primitive under
//! it is `unicode:characters_to_*` (a DREAM BIF). So a divergence here roots
//! in that BIF or in the interpreter, never in a DREAM reimplementation of
//! `string`. Each case drives a zero-arity wrapper in the
//! `string_differential` fixture (which calls one `string:*` function) and
//! asserts the result equals the OTP 29.0.5 value captured via
//! `mise exec -- escript`.
//!
//! Expected values are constructed directly as `Term`s rather than parsed
//! from term notation: the grapheme API returns improper lists
//! (`[CP | Binary]`) and `pad`/`graphemes` return nested mixed int/binary/list
//! structures the shared term-notation parser does not model. Building the
//! `Term`s here keeps each expectation explicit and exact.
//!
//! OTP source: `lib/stdlib/src/string.erl`, `lib/stdlib/src/unicode_util.erl`.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::{Harness, Term};

/// The OTP stdlib modules `string` depends on, plus the fixture itself. Order
/// is dependency-first so each load resolves its imports.
const DEPS: &[&str] = &[
    "otp/binary",
    "otp/unicode_util",
    "otp/unicode",
    "otp/lists",
    "otp/string",
    "string_differential",
];

fn harness() -> Harness {
    let mut h = Harness::new();
    for dep in DEPS {
        h.load_fixture(dep)
            .unwrap_or_else(|e| panic!("load_fixture({dep:?}) failed: {e}"));
    }
    h
}

// ---------------------------------------------------------------------------
// Term builders
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
}

/// A proper list from a vec of terms.
fn list(elems: Vec<Term>) -> Term {
    elems
        .into_iter()
        .rev()
        .fold(Term::Nil, |tail, t| cons(t, tail))
}

/// An improper list `[elems... | tail]` -- the `[CP | Binary]` shape the
/// grapheme API returns.
fn improper(elems: Vec<Term>, tail: Term) -> Term {
    elems.into_iter().rev().fold(tail, |t, e| cons(e, t))
}

fn ints(cps: &[i64]) -> Term {
    list(cps.iter().map(|&c| integer(c)).collect())
}

fn bin(s: &str) -> Term {
    Term::Binary(s.as_bytes().to_vec())
}

fn bin_bytes(bytes: &[u8]) -> Term {
    Term::Binary(bytes.to_vec())
}

/// Run `string_differential:F/0` and assert the result equals `expected`.
fn check(h: &Harness, f: &str, expected: Term) {
    let got = h
        .run_scheduled_etf("string_differential", f, &[])
        .result
        .map(portable)
        .expect("selected fixture call must succeed");
    assert_eq!(
        got, expected,
        "string_differential:{f}/0 diverged from OTP 29.0.5\n  got:      {got:?}\n  expected: {expected:?}"
    );
}

// ---------------------------------------------------------------------------
// length: grapheme clusters, not codepoints
// ---------------------------------------------------------------------------

#[test]
fn length_counts_grapheme_clusters() {
    let h = harness();
    // 'a' + U+0301 combining acute = one grapheme.
    check(&h, "len_combining", integer(1));
    // man-woman-girl family joined by ZWJ = one grapheme.
    check(&h, "len_zwj_emoji", integer(1));
    // Regional indicators S + E = one flag grapheme.
    check(&h, "len_regional", integer(1));
    // CR and LF do NOT cluster in OTP's unicode_util: "a\r\nb" = 3 graphemes.
    check(&h, "len_crlf", integer(3));
    check(&h, "len_plain", integer(5));
    // 'e' with acute is one codepoint here, so one grapheme.
    check(&h, "len_binary_multibyte", integer(5));
}

// ---------------------------------------------------------------------------
// to_graphemes / next_grapheme / next_codepoint
// ---------------------------------------------------------------------------

#[test]
fn to_graphemes_and_iterators() {
    let h = harness();
    // [[97,769],98]
    check(
        &h,
        "graphemes_combining",
        list(vec![ints(&[97, 769]), integer(98)]),
    );
    // [97,"\r\n",98] = [97,[13,10],98]
    check(
        &h,
        "graphemes_crlf",
        list(vec![integer(97), ints(&[13, 10]), integer(98)]),
    );
    // next_grapheme on a list returns [Grapheme | Rest] -> [[97,769],98]
    check(
        &h,
        "next_grapheme_combining",
        list(vec![ints(&[97, 769]), integer(98)]),
    );
    // next_codepoint on a binary returns an improper [CP | Binary]: [104|<<"i">>]
    check(
        &h,
        "next_codepoint_bin",
        improper(vec![integer(104)], bin("i")),
    );
}

// ---------------------------------------------------------------------------
// casefold / case mapping (full folding)
// ---------------------------------------------------------------------------

#[test]
fn casefold_and_case_mapping() {
    let h = harness();
    // Eszett full-folds to "ss".
    check(&h, "casefold_eszett", bin("gross"));
    // Final-sigma stays sigma under casefold: <<206,177,207,131>>.
    check(&h, "casefold_sigma", bin_bytes(&[206, 177, 207, 131]));
    check(&h, "casefold_ascii", bin("hello"));
    // Eszett uppercases to "SS".
    check(&h, "uppercase_eszett", bin("GROSS"));
    check(&h, "uppercase_ascii", bin("HELLO"));
    check(&h, "lowercase_ascii", bin("hello"));
    // Capital dotted I (U+0130) lowercases to "i" + combining dot above.
    check(&h, "lowercase_turkish_dotted", bin_bytes(&[105, 204, 135]));
    // DZ digraph (U+01C6) titlecases to Dz (U+01C5) = <<199,133>>.
    check(&h, "titlecase_dz", bin_bytes(&[199, 133]));
}

// ---------------------------------------------------------------------------
// equal with case insensitivity (incl. the casefold+nocase apply path)
// ---------------------------------------------------------------------------

#[test]
fn equal_case_insensitive() {
    let h = harness();
    check(&h, "equal_nocase", atom("true"));
    // equal/4 with {true, casefold}: "groß" full-folds to "gross" == "GROSS".
    // This path drives `unicode_util:Norm(A0)` via the {apply,1} opcode; it
    // regressed to `undef` before the apply-opcode module-table fix.
    check(&h, "equal_casefold", atom("true"));
    check(&h, "equal_plain_false", atom("false"));
}

/// Direct regression guard for the apply-opcode fix: a dynamic
/// `unicode_util:Norm(Bin)` (Norm bound to a variable) resolves the loaded
/// `unicode_util` module instead of raising `undef`.
#[test]
fn dynamic_apply_into_loaded_module() {
    let h = harness();
    check(
        &h,
        "dynamic_apply_loaded_module",
        improper(vec![integer(103)], bin_bytes(&[114, 111, 195, 159])),
    );
}

// ---------------------------------------------------------------------------
// to_integer / to_float: {Num, Rest} | {error, Reason}
// ---------------------------------------------------------------------------

#[test]
fn to_integer_and_to_float() {
    let h = harness();
    // {123,"abc"}
    check(
        &h,
        "to_integer_rest",
        Term::Tuple(vec![integer(123), ints(&[97, 98, 99])]),
    );
    // Leading whitespace is not consumed -> {error, no_integer}.
    check(
        &h,
        "to_integer_sign",
        Term::Tuple(vec![atom("error"), atom("no_integer")]),
    );
    // {7,[]}
    check(
        &h,
        "to_integer_plus",
        Term::Tuple(vec![integer(7), Term::Nil]),
    );
    check(
        &h,
        "to_integer_garbage",
        Term::Tuple(vec![atom("error"), atom("no_integer")]),
    );
    check(
        &h,
        "to_integer_leadingws",
        Term::Tuple(vec![atom("error"), atom("no_integer")]),
    );
    // {3.5,"xyz"}
    check(
        &h,
        "to_float_rest",
        Term::Tuple(vec![
            Term::Float(3.5_f64.try_into().expect("finite OTP float")),
            ints(&[120, 121, 122]),
        ]),
    );
    // A bare integer is not a float -> {error, no_float}.
    check(
        &h,
        "to_float_noint",
        Term::Tuple(vec![atom("error"), atom("no_float")]),
    );
    // {-2.5,[]}
    check(
        &h,
        "to_float_neg",
        Term::Tuple(vec![
            Term::Float((-2.5_f64).try_into().expect("finite OTP float")),
            Term::Nil,
        ]),
    );
}

// ---------------------------------------------------------------------------
// jaro_similarity: exact float
// ---------------------------------------------------------------------------

#[test]
fn jaro_similarity_exact_float() {
    let h = harness();
    check(
        &h,
        "jaro_martha",
        Term::Float(
            0.944_444_444_444_444_5_f64
                .try_into()
                .expect("finite OTP float"),
        ),
    );
    check(
        &h,
        "jaro_zero",
        Term::Float(0.0_f64.try_into().expect("finite OTP float")),
    );
    check(
        &h,
        "jaro_identical",
        Term::Float(1.0_f64.try_into().expect("finite OTP float")),
    );
}

// ---------------------------------------------------------------------------
// slice / trim / pad / take on grapheme boundaries
// ---------------------------------------------------------------------------

#[test]
fn slice_trim_pad_take() {
    let h = harness();
    // slice past the [a + combining] grapheme -> "bc" (a codepoint list).
    check(&h, "slice_combining", ints(&[98, 99]));
    check(&h, "slice_len", bin("ell"));
    check(&h, "trim_both", bin("hi"));
    check(&h, "trim_leading", bin("hi  "));
    // pad leading: ["  ", <<"x">>]  (the pad is a codepoint list [32,32]).
    check(&h, "pad_leading", list(vec![ints(&[32, 32]), bin("x")]));
    // pad trailing: [<<"x">>, 32, 32]  (the pad codepoints are spliced in).
    check(
        &h,
        "pad_trailing",
        list(vec![bin("x"), integer(32), integer(32)]),
    );
    // take alpha prefix -> {<<"abc">>, <<"123">>}
    check(&h, "take_alpha", Term::Tuple(vec![bin("abc"), bin("123")]));
    // take complement (non-alpha prefix) -> {<<"123">>, <<"abc">>}
    check(
        &h,
        "take_complement",
        Term::Tuple(vec![bin("123"), bin("abc")]),
    );
}

// ---------------------------------------------------------------------------
// split / lexemes / find / prefix / replace
// ---------------------------------------------------------------------------

#[test]
fn split_lexemes_find_prefix_replace() {
    let h = harness();
    check(&h, "split_all", list(vec![bin("a"), bin("b"), bin("c")]));
    check(&h, "split_first", list(vec![bin("a"), bin("b,c")]));
    // Multiple separators collapse (empty lexemes dropped).
    check(
        &h,
        "lexemes_multisep",
        list(vec![bin("a"), bin("b"), bin("c")]),
    );
    check(&h, "nth_lexeme", bin("b"));
    check(&h, "find_leading", bin("world"));
    // trailing direction returns the substring from the LAST match onward.
    check(&h, "find_trailing", bin("lo"));
    check(&h, "prefix_match", bin("llo"));
    check(&h, "prefix_nomatch", atom("nomatch"));
    // replace/4 all: the result interleaves the unmatched parts and the
    // replacement, it does NOT flatten to a single binary.
    check(
        &h,
        "replace_all",
        list(vec![bin("a"), bin("-"), bin("b"), bin("-"), bin("c")]),
    );
    // reverse keeps each grapheme cluster intact; one cluster here -> [[97,769]]
    check(&h, "reverse_combining", list(vec![ints(&[97, 769])]));
}

// ---------------------------------------------------------------------------
// Greek sigma case mapping: uppercase/lowercase/casefold context
// ---------------------------------------------------------------------------

#[test]
fn greek_sigma_case_mapping() {
    let h = harness();
    // U+03C3 lowercase sigma -> uppercase U+03A3 = <<206,163>>.
    check(&h, "uppercase_sigma", bin_bytes(&[206, 163]));
    // U+03A3 uppercase sigma -> lowercase U+03C3 = <<207,131>>.
    check(&h, "lowercase_sigma_upper", bin_bytes(&[207, 131]));
    // U+03C2 final sigma -> uppercase U+03A3 (no context distinction here).
    check(&h, "uppercase_final_sigma", bin_bytes(&[206, 163]));
    // U+03C2 casefold -> lowercase sigma U+03C3 (not final sigma).
    check(&h, "casefold_final_sigma", bin_bytes(&[207, 131]));
    // U+01C6 DZ digraph uppercases to DZ U+01C4 = <<199,132>>.
    check(&h, "uppercase_dz_digraph", bin_bytes(&[199, 132]));
}

// ---------------------------------------------------------------------------
// string:find on grapheme / codepoint boundaries
// ---------------------------------------------------------------------------

#[test]
fn find_on_grapheme_boundaries() {
    let h = harness();
    // find "xy" starting after emoji codepoint (4-byte UTF-8 prefix).
    check(&h, "find_after_emoji", bin("xyz"));
    // find "bc" starting after a+combining-acute grapheme cluster.
    check(&h, "find_after_combining", bin("bc"));
}

// ---------------------------------------------------------------------------
// string:replace result shape and string:equal/4 normalization
// ---------------------------------------------------------------------------

#[test]
fn replace_result_shape_and_equal_normalization() {
    let h = harness();
    // replace/4 all commas: result is a list of binaries.
    check(
        &h,
        "replace_all_result_shape",
        list(vec![bin("a"), bin("-"), bin("b"), bin("-"), bin("c")]),
    );
    // equal/4 with nfc: a + combining acute == precomposed a-acute.
    check(&h, "equal_nfc_decomposed", atom("true"));
    // equal/4 with nfd: same pair, NFD normalization path.
    check(&h, "equal_nfd_decomposed", atom("true"));
}
