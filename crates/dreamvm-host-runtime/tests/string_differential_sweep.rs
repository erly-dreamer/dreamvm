//! Differential-discovery sweep for the `string:` module surface vs the pinned OTP.
//!
//! DREAM runs OTP's `string.beam` directly (no native shadowing). This suite
//! drives the key `string:` APIs through a scheduled VM and asserts byte/
//! codepoint-exact equality with pinned OTP. Every expected value was
//! captured via `mise exec erlang -- erl -eval '...' -noshell -s init stop`.
//!
//! # Coverage
//!
//! `string:prefix/2`, `string:find/2,3`, `string:pad/2,3,4`, `string:take/2,3,4`,
//! `string:nth_lexeme/3`, `string:lexemes/2`, `string:trim/1,2,3`,
//! `string:split/2,3`, `string:replace/3,4`, `string:length/1`, `string:slice/2,3`,
//! `string:uppercase/1`, `string:lowercase/1`, `string:titlecase/1`,
//! `string:casefold/1`, `string:reverse/1`, `string:equal/2,3,4`.
//!
//! # Why `run_scheduled`
//!
//! `string:` functions are implemented in `string.beam` (pure Erlang). They
//! cross-call `unicode_util`, `unicode`, `lists`, and `binary` -- all of which
//! need a populated module_table. `run_scheduled` is the production-faithful
//! entry. See `unicode_normalization_oracle.rs` for the same rationale.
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
// Term builders
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

fn bin(s: &str) -> Term {
    Term::Binary(s.as_bytes().to_vec())
}

fn cons(head: Term, mut tail: Term) -> Term {
    if let Term::List { elements, .. } = &mut tail {
        elements.insert(0, head);
        tail
    } else {
        Term::List {
            elements: vec![head],
            tail: Box::new(tail),
        }
    }
}

fn int(n: i64) -> Term {
    Term::Integer(i32::try_from(n).expect("string fixture integer fits ETF INTEGER_EXT"))
}

/// Build a proper Erlang charlist (list of codepoints) from a Rust `&str`.
fn str_term(s: &str) -> Term {
    s.chars()
        .rev()
        .fold(Term::Nil, |acc, c| cons(int(c as i64), acc))
}

/// Build a proper list from raw codepoints.
fn cps(codepoints: &[i64]) -> Term {
    codepoints
        .iter()
        .rev()
        .fold(Term::Nil, |acc, &c| cons(int(c), acc))
}

// ---------------------------------------------------------------------------
// Expected-value shape for structural comparison
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expect {
    Int(i64),
    Atom(String),
    Bin(Vec<u8>),
    /// Proper list of items.
    List(Vec<Expect>),
    /// 2-tuple.
    Tuple2(Box<Expect>, Box<Expect>),
}

fn expect_atom(s: &str) -> Expect {
    Expect::Atom(s.to_owned())
}

fn expect_bin(s: &str) -> Expect {
    Expect::Bin(s.as_bytes().to_vec())
}

fn expect_str(s: &str) -> Expect {
    Expect::List(s.chars().map(|c| Expect::Int(c as i64)).collect())
}

fn expect_int(n: i64) -> Expect {
    Expect::Int(n)
}

fn expect_list(items: Vec<Expect>) -> Expect {
    Expect::List(items)
}

fn expect_tuple2(a: Expect, b: Expect) -> Expect {
    Expect::Tuple2(Box::new(a), Box::new(b))
}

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
        EtfTerm::Tuple(elems) => match elems.len() {
            2 => Expect::Tuple2(
                Box::new(to_expect(&elems[0])),
                Box::new(to_expect(&elems[1])),
            ),
            n => panic!("unexpected tuple arity {n} in string sweep"),
        },
        other => panic!("unexpected term shape: {other:?}"),
    }
}

fn run_terms(vm: &TestVm, f: &str, args: &[Term]) -> Result<EtfTerm, String> {
    selected_value::run_etf(&mut vm.borrow_mut(), "string", f, args).map(selected_value::into_etf)
}

fn assert_str(vm: &TestVm, label: &str, f: &str, args: &[Term], expected: Expect) {
    let got =
        run_terms(vm, f, args).unwrap_or_else(|e| panic!("[{label}] string:{f} raised: {e:?}"));
    let got_e = to_expect(&got);
    assert_eq!(
        got_e, expected,
        "[{label}] string:{f} diverged from the pinned OTP"
    );
}

// ---------------------------------------------------------------------------
// string:length/1
// ---------------------------------------------------------------------------

/// `string:length(<<"hello">>)` -> `5`.
/// The pinned OTP: grapheme-cluster count, not byte count.
#[test]
fn length_binary() {
    let vm = build_vm();
    assert_str(&vm, "length_bin", "length", &[bin("hello")], expect_int(5));
}

/// `string:length("hello")` -> `5`.
#[test]
fn length_list() {
    let vm = build_vm();
    assert_str(
        &vm,
        "length_list",
        "length",
        &[str_term("hello")],
        expect_int(5),
    );
}

/// Combining characters count as ONE grapheme cluster.
/// The pinned OTP: `string:length([101, 769])` -> `1` (e + combining acute = 1 cluster).
#[test]
fn length_combining_char_is_one_grapheme() {
    let vm = build_vm();
    assert_str(
        &vm,
        "length_combining",
        "length",
        &[cps(&[101, 769])],
        expect_int(1),
    );
}

/// ZWJ emoji sequence counts as ONE grapheme cluster.
/// The pinned OTP: `string:length([128104, 8205, 128105])` -> `1`.
#[test]
fn length_zwj_emoji_is_one_grapheme() {
    let vm = build_vm();
    assert_str(
        &vm,
        "length_zwj",
        "length",
        &[cps(&[128104, 8205, 128105])],
        expect_int(1),
    );
}

/// Two regional indicator codepoints form ONE flag grapheme cluster.
/// The pinned OTP: `string:length([127466, 127480])` -> `1`.
#[test]
fn length_regional_indicators_one_grapheme() {
    let vm = build_vm();
    assert_str(
        &vm,
        "length_flag",
        "length",
        &[cps(&[127466, 127480])],
        expect_int(1),
    );
}

// ---------------------------------------------------------------------------
// string:slice/2,3
// ---------------------------------------------------------------------------

/// `string:slice(<<"hello world">>, 6, 5)` -> `<<"world">>`.
/// The pinned OTP: grapheme-cluster indexed.
#[test]
fn slice_binary_with_length() {
    let vm = build_vm();
    assert_str(
        &vm,
        "slice_bin",
        "slice",
        &[bin("hello world"), int(6), int(5)],
        expect_bin("world"),
    );
}

/// `string:slice(<<"hello">>, 2)` -> `<<"llo">>`.
#[test]
fn slice_binary_from_offset() {
    let vm = build_vm();
    assert_str(
        &vm,
        "slice_from_offset",
        "slice",
        &[bin("hello"), int(2)],
        expect_bin("llo"),
    );
}

/// `string:slice("hello", 1, 3)` -> `"ell"`.
#[test]
fn slice_list_with_length() {
    let vm = build_vm();
    assert_str(
        &vm,
        "slice_list",
        "slice",
        &[str_term("hello"), int(1), int(3)],
        expect_str("ell"),
    );
}

// ---------------------------------------------------------------------------
// string:prefix/2
// ---------------------------------------------------------------------------

/// `string:prefix(<<"hello world">>, <<"hello">>)` -> `<<" world">>`.
/// OTP 29.0.5: returns the REMAINDER chardata after stripping the prefix.
#[test]
fn prefix_match_binary_returns_remainder() {
    let vm = build_vm();
    assert_str(
        &vm,
        "prefix_match_bin",
        "prefix",
        &[bin("hello world"), bin("hello")],
        expect_bin(" world"),
    );
}

/// `string:prefix(<<"hello world">>, <<"world">>)` -> `nomatch`.
/// The pinned OTP: returns `nomatch` atom when the prefix is absent.
#[test]
fn prefix_no_match_returns_nomatch() {
    let vm = build_vm();
    assert_str(
        &vm,
        "prefix_nomatch",
        "prefix",
        &[bin("hello world"), bin("world")],
        expect_atom("nomatch"),
    );
}

/// `string:prefix(<<"hello">>, <<>>)` -> `<<"hello">>`.
/// OTP 29.0.5: empty prefix strips nothing, returns the full string.
#[test]
fn prefix_empty_prefix_returns_full() {
    let vm = build_vm();
    assert_str(
        &vm,
        "prefix_empty",
        "prefix",
        &[bin("hello"), bin("")],
        expect_bin("hello"),
    );
}

/// `string:prefix("hello world", "hello")` -> `" world"` (charlist).
#[test]
fn prefix_match_list_returns_remainder() {
    let vm = build_vm();
    assert_str(
        &vm,
        "prefix_match_list",
        "prefix",
        &[str_term("hello world"), str_term("hello")],
        expect_str(" world"),
    );
}

// ---------------------------------------------------------------------------
// string:find/2,3
// ---------------------------------------------------------------------------

/// `string:find(<<"hello world">>, <<"world">>)` -> `<<"world">>`.
/// The pinned OTP: returns the SUFFIX starting from the match position.
#[test]
fn find_leading_returns_suffix() {
    let vm = build_vm();
    assert_str(
        &vm,
        "find_leading",
        "find",
        &[bin("hello world"), bin("world")],
        expect_bin("world"),
    );
}

/// `string:find(<<"hello">>, <<"xyz">>)` -> `nomatch`.
#[test]
fn find_no_match_returns_nomatch() {
    let vm = build_vm();
    assert_str(
        &vm,
        "find_nomatch",
        "find",
        &[bin("hello"), bin("xyz")],
        expect_atom("nomatch"),
    );
}

/// `string:find(<<"hello world">>, <<"o">>, trailing)` -> `<<"orld">>`.
/// The pinned OTP: trailing direction finds the LAST occurrence.
#[test]
fn find_trailing_returns_last_suffix() {
    let vm = build_vm();
    assert_str(
        &vm,
        "find_trailing",
        "find",
        &[bin("hello world"), bin("o"), atom("trailing")],
        expect_bin("orld"),
    );
}

/// `string:find("hello world", "world")` -> `"world"` (charlist).
#[test]
fn find_list_returns_charlist_suffix() {
    let vm = build_vm();
    assert_str(
        &vm,
        "find_list",
        "find",
        &[str_term("hello world"), str_term("world")],
        expect_str("world"),
    );
}

/// `string:find(<<"hello world">>, <<"o">>, leading)` -> `<<"o world">>`.
/// The pinned OTP: leading direction finds the first occurrence.
#[test]
fn find_leading_explicit_direction() {
    let vm = build_vm();
    assert_str(
        &vm,
        "find_leading_explicit",
        "find",
        &[bin("hello world"), bin("o"), atom("leading")],
        expect_bin("o world"),
    );
}

// ---------------------------------------------------------------------------
// string:pad/2,3,4
// ---------------------------------------------------------------------------

/// `string:pad(<<"hello">>, 8)` -> `[<<"hello">>,32,32,32]`.
/// OTP 29.0.5: returns a DEEP LIST (chardata). Default direction is trailing.
/// Padding elements are bare codepoint integers in the list.
#[test]
fn pad_trailing_default_returns_deep_list() {
    let vm = build_vm();
    // OTP: [<<"hello">>,32,32,32]
    let expected = expect_list(vec![
        expect_bin("hello"),
        expect_int(32),
        expect_int(32),
        expect_int(32),
    ]);
    assert_str(
        &vm,
        "pad_trailing",
        "pad",
        &[bin("hello"), int(8)],
        expected,
    );
}

/// `string:pad(<<"hello">>, 8, leading)` -> `["   ",<<"hello">>]`.
/// The pinned OTP: leading pad -- spaces first (as a charlist), then the string.
#[test]
fn pad_leading_returns_spaces_then_string() {
    let vm = build_vm();
    // OTP: ["   ",<<"hello">>]
    let expected = expect_list(vec![expect_str("   "), expect_bin("hello")]);
    assert_str(
        &vm,
        "pad_leading",
        "pad",
        &[bin("hello"), int(8), atom("leading")],
        expected,
    );
}

/// `string:pad(<<"hello">>, 8, both)` -> `[" ",<<"hello">>," ",32]`.
/// The pinned OTP: both sides -- spaces split between front and back.
/// The odd padding byte ends up in the trailing position.
#[test]
fn pad_both_splits_padding() {
    let vm = build_vm();
    // OTP: [" ",<<"hello">>," ",32]
    let expected = expect_list(vec![
        expect_str(" "),
        expect_bin("hello"),
        expect_str(" "),
        expect_int(32),
    ]);
    assert_str(
        &vm,
        "pad_both",
        "pad",
        &[bin("hello"), int(8), atom("both")],
        expected,
    );
}

/// `string:pad("hello", 8, trailing, $*)` -> `["hello",42,42,42]`.
/// The pinned OTP: custom pad character -- asterisk (codepoint 42).
#[test]
fn pad_custom_char() {
    let vm = build_vm();
    // OTP: ["hello",42,42,42]
    let expected = expect_list(vec![
        expect_str("hello"),
        expect_int(42),
        expect_int(42),
        expect_int(42),
    ]);
    assert_str(
        &vm,
        "pad_custom_char",
        "pad",
        &[str_term("hello"), int(8), atom("trailing"), int(42)],
        expected,
    );
}

/// `string:pad(<<"hello">>, 5)` -> `[<<"hello">>]`.
/// OTP 29.0.5: when already at the requested length, returns a single-element chardata list.
#[test]
fn pad_exact_length_no_padding() {
    let vm = build_vm();
    // OTP: [<<"hello">>]
    let expected = expect_list(vec![expect_bin("hello")]);
    assert_str(&vm, "pad_exact", "pad", &[bin("hello"), int(5)], expected);
}

// ---------------------------------------------------------------------------
// string:take/2,3,4
// ---------------------------------------------------------------------------

/// `string:take("hello123", "abcdefghijklmnopqrstuvwxyz")` -> `{"hello","123"}`.
/// OTP 29.0.5: returns a 2-tuple `{Taken, Rest}`.
#[test]
fn take_forward_letters() {
    let vm = build_vm();
    let alphabet = str_term("abcdefghijklmnopqrstuvwxyz");
    let expected = expect_tuple2(expect_str("hello"), expect_str("123"));
    assert_str(
        &vm,
        "take_fwd",
        "take",
        &[str_term("hello123"), alphabet],
        expected,
    );
}

/// `string:take("123hello", "abcdefghijklmnopqrstuvwxyz", true)` -> `{"123","hello"}`.
/// The pinned OTP: complement=true -- takes while NOT in the set.
#[test]
fn take_complement_takes_non_letters() {
    let vm = build_vm();
    let alphabet = str_term("abcdefghijklmnopqrstuvwxyz");
    let expected = expect_tuple2(expect_str("123"), expect_str("hello"));
    assert_str(
        &vm,
        "take_complement",
        "take",
        &[str_term("123hello"), alphabet, atom("true")],
        expected,
    );
}

/// `string:take("hello123", "abcdefghijklmnopqrstuvwxyz", false, trailing)`.
/// OTP 29.0.5: -> `{"hello123",[]}` -- scan from back, no trailing letters in "hello123".
#[test]
fn take_trailing_no_trailing_letters() {
    let vm = build_vm();
    let alphabet = str_term("abcdefghijklmnopqrstuvwxyz");
    // The "taken" part is empty list [], the "rest" is the full string
    // Wait -- OTP says: take("hello123", alpha, false, trailing) -> {"hello123",[]}
    // meaning the REST (what was NOT taken from the back) is "hello123",
    // and the TAKEN part (tail that matched) is [].
    // Actually OTP returns {Leading, Tail}: {Rest, Taken} when trailing.
    // OTP probe: string:take("hello123", lists:seq($a,$z), false, trailing) -> {"hello123",[]}
    let expected = expect_tuple2(expect_str("hello123"), expect_list(vec![]));
    assert_str(
        &vm,
        "take_trailing",
        "take",
        &[
            str_term("hello123"),
            alphabet,
            atom("false"),
            atom("trailing"),
        ],
        expected,
    );
}

// ---------------------------------------------------------------------------
// string:lexemes/2
// ---------------------------------------------------------------------------

/// `string:lexemes(<<"hello world">>, " ")` -> `[<<"hello">>,<<"world">>]`.
/// The pinned OTP: binary input, binary output elements.
#[test]
fn lexemes_binary() {
    let vm = build_vm();
    let expected = expect_list(vec![expect_bin("hello"), expect_bin("world")]);
    assert_str(
        &vm,
        "lexemes_bin",
        "lexemes",
        &[bin("hello world"), str_term(" ")],
        expected,
    );
}

/// `string:lexemes("hello, world; foo", ", ;")` -> `["hello","world","foo"]`.
/// The pinned OTP: multiple separator chars in the set.
#[test]
fn lexemes_multiple_separators() {
    let vm = build_vm();
    let seps = str_term(", ;");
    let expected = expect_list(vec![
        expect_str("hello"),
        expect_str("world"),
        expect_str("foo"),
    ]);
    assert_str(
        &vm,
        "lexemes_multi_sep",
        "lexemes",
        &[str_term("hello, world; foo"), seps],
        expected,
    );
}

// ---------------------------------------------------------------------------
// string:nth_lexeme/3
// ---------------------------------------------------------------------------

/// `string:nth_lexeme("hello world foo", 1, " ")` -> `"hello"`.
/// The pinned OTP: 1-indexed lexeme extraction.
#[test]
fn nth_lexeme_first() {
    let vm = build_vm();
    assert_str(
        &vm,
        "nth_lexeme_1",
        "nth_lexeme",
        &[str_term("hello world foo"), int(1), str_term(" ")],
        expect_str("hello"),
    );
}

/// `string:nth_lexeme("hello world foo", 2, " ")` -> `"world"`.
#[test]
fn nth_lexeme_second() {
    let vm = build_vm();
    assert_str(
        &vm,
        "nth_lexeme_2",
        "nth_lexeme",
        &[str_term("hello world foo"), int(2), str_term(" ")],
        expect_str("world"),
    );
}

/// `string:nth_lexeme("hello world foo", 3, " ")` -> `"foo"`.
#[test]
fn nth_lexeme_third() {
    let vm = build_vm();
    assert_str(
        &vm,
        "nth_lexeme_3",
        "nth_lexeme",
        &[str_term("hello world foo"), int(3), str_term(" ")],
        expect_str("foo"),
    );
}

// ---------------------------------------------------------------------------
// string:trim/1,2,3
// ---------------------------------------------------------------------------

/// `string:trim(<<"  hello  ">>)` -> `<<"hello">>`.
/// The pinned OTP: default trims both sides, whitespace only.
#[test]
fn trim_both_default() {
    let vm = build_vm();
    assert_str(
        &vm,
        "trim_both_default",
        "trim",
        &[bin("  hello  ")],
        expect_bin("hello"),
    );
}

/// `string:trim(<<"  hello  ">>, leading)` -> `<<"hello  ">>`.
#[test]
fn trim_leading() {
    let vm = build_vm();
    assert_str(
        &vm,
        "trim_leading",
        "trim",
        &[bin("  hello  "), atom("leading")],
        expect_bin("hello  "),
    );
}

/// `string:trim(<<"  hello  ">>, trailing)` -> `<<"  hello">>`.
#[test]
fn trim_trailing() {
    let vm = build_vm();
    assert_str(
        &vm,
        "trim_trailing",
        "trim",
        &[bin("  hello  "), atom("trailing")],
        expect_bin("  hello"),
    );
}

/// `string:trim(<<"...hello...">>, both, ".")` -> `<<"hello">>`.
/// The pinned OTP: custom separator characters.
#[test]
fn trim_custom_chars() {
    let vm = build_vm();
    assert_str(
        &vm,
        "trim_custom",
        "trim",
        &[bin("...hello..."), atom("both"), str_term(".")],
        expect_bin("hello"),
    );
}

/// `string:trim(<<"\t hello \n">>, both)` -> `<<"hello">>`.
/// The pinned OTP: default separator includes tab and newline.
#[test]
fn trim_whitespace_tab_newline() {
    let vm = build_vm();
    assert_str(
        &vm,
        "trim_tab_newline",
        "trim",
        &[bin("\t hello \n"), atom("both")],
        expect_bin("hello"),
    );
}

// ---------------------------------------------------------------------------
// string:split/2,3
// ---------------------------------------------------------------------------

/// `string:split(<<"hello world foo">>, <<" ">>)` -> `[<<"hello">>,<<"world foo">>]`.
/// The pinned OTP: default direction is leading (first occurrence only).
#[test]
fn split_leading_default() {
    let vm = build_vm();
    let expected = expect_list(vec![expect_bin("hello"), expect_bin("world foo")]);
    assert_str(
        &vm,
        "split_leading_default",
        "split",
        &[bin("hello world foo"), bin(" ")],
        expected,
    );
}

/// `string:split(<<"hello world foo">>, <<" ">>, all)`.
/// OTP 29.0.5: -> `[<<"hello">>,<<"world">>,<<"foo">>]`.
#[test]
fn split_all() {
    let vm = build_vm();
    let expected = expect_list(vec![
        expect_bin("hello"),
        expect_bin("world"),
        expect_bin("foo"),
    ]);
    assert_str(
        &vm,
        "split_all",
        "split",
        &[bin("hello world foo"), bin(" "), atom("all")],
        expected,
    );
}

/// `string:split(<<"hello world foo">>, <<" ">>, trailing)`.
/// OTP 29.0.5: -> `[<<"hello world">>,<<"foo">>]`.
#[test]
fn split_trailing() {
    let vm = build_vm();
    let expected = expect_list(vec![expect_bin("hello world"), expect_bin("foo")]);
    assert_str(
        &vm,
        "split_trailing",
        "split",
        &[bin("hello world foo"), bin(" "), atom("trailing")],
        expected,
    );
}

// ---------------------------------------------------------------------------
// string:replace/3,4
// ---------------------------------------------------------------------------

/// `string:replace(<<"hello world">>, <<"world">>, <<"there">>)`.
/// OTP 29.0.5: -> `[<<"hello ">>,<<"there">>,<<>>]`. Chardata list output.
#[test]
fn replace_first_occurrence() {
    let vm = build_vm();
    // OTP: [<<"hello ">>,<<"there">>,<<>>]
    let expected = expect_list(vec![
        expect_bin("hello "),
        expect_bin("there"),
        expect_bin(""),
    ]);
    assert_str(
        &vm,
        "replace_first",
        "replace",
        &[bin("hello world"), bin("world"), bin("there")],
        expected,
    );
}

/// `string:replace(<<"aa">>, <<"a">>, <<"b">>, all)`.
/// OTP 29.0.5: -> `[<<>>,<<"b">>,<<>>,<<"b">>,<<>>]`.
#[test]
fn replace_all_occurrences() {
    let vm = build_vm();
    let expected = expect_list(vec![
        expect_bin(""),
        expect_bin("b"),
        expect_bin(""),
        expect_bin("b"),
        expect_bin(""),
    ]);
    assert_str(
        &vm,
        "replace_all",
        "replace",
        &[bin("aa"), bin("a"), bin("b"), atom("all")],
        expected,
    );
}

/// `string:replace(<<"aa">>, <<"a">>, <<"b">>, leading)`.
/// OTP 29.0.5: -> `[<<>>,<<"b">>,<<"a">>]`.
#[test]
fn replace_leading() {
    let vm = build_vm();
    let expected = expect_list(vec![expect_bin(""), expect_bin("b"), expect_bin("a")]);
    assert_str(
        &vm,
        "replace_leading",
        "replace",
        &[bin("aa"), bin("a"), bin("b"), atom("leading")],
        expected,
    );
}

/// `string:replace(<<"aa">>, <<"a">>, <<"b">>, trailing)`.
/// OTP 29.0.5: -> `[<<"a">>,<<"b">>,<<>>]`.
#[test]
fn replace_trailing() {
    let vm = build_vm();
    let expected = expect_list(vec![expect_bin("a"), expect_bin("b"), expect_bin("")]);
    assert_str(
        &vm,
        "replace_trailing",
        "replace",
        &[bin("aa"), bin("a"), bin("b"), atom("trailing")],
        expected,
    );
}

// ---------------------------------------------------------------------------
// string:uppercase/1, string:lowercase/1
// ---------------------------------------------------------------------------

/// `string:uppercase("hello")` -> `"HELLO"`.
/// OTP 29.0.5: list input -> list output.
#[test]
fn uppercase_list() {
    let vm = build_vm();
    assert_str(
        &vm,
        "uppercase_list",
        "uppercase",
        &[str_term("hello")],
        expect_str("HELLO"),
    );
}

/// `string:uppercase(<<"hello">>)` -> `<<"HELLO">>`.
/// OTP 29.0.5: binary input -> binary output.
#[test]
fn uppercase_binary() {
    let vm = build_vm();
    assert_str(
        &vm,
        "uppercase_bin",
        "uppercase",
        &[bin("hello")],
        expect_bin("HELLO"),
    );
}

/// `string:lowercase("HELLO")` -> `"hello"`.
#[test]
fn lowercase_list() {
    let vm = build_vm();
    assert_str(
        &vm,
        "lowercase_list",
        "lowercase",
        &[str_term("HELLO")],
        expect_str("hello"),
    );
}

/// `string:lowercase(<<"HELLO">>)` -> `<<"hello">>`.
#[test]
fn lowercase_binary() {
    let vm = build_vm();
    assert_str(
        &vm,
        "lowercase_bin",
        "lowercase",
        &[bin("HELLO")],
        expect_bin("hello"),
    );
}

// ---------------------------------------------------------------------------
// string:titlecase/1
// ---------------------------------------------------------------------------

/// `string:titlecase("hello world")` -> `"Hello world"`.
/// The pinned OTP: only the first grapheme is title-cased.
#[test]
fn titlecase_list() {
    let vm = build_vm();
    assert_str(
        &vm,
        "titlecase_list",
        "titlecase",
        &[str_term("hello world")],
        expect_str("Hello world"),
    );
}

/// `string:titlecase(<<"hello world">>)` -> `<<"Hello world">>`.
#[test]
fn titlecase_binary() {
    let vm = build_vm();
    assert_str(
        &vm,
        "titlecase_bin",
        "titlecase",
        &[bin("hello world")],
        expect_bin("Hello world"),
    );
}

// ---------------------------------------------------------------------------
// string:casefold/1
// ---------------------------------------------------------------------------

/// `string:casefold("HELLO WORLD")` -> `"hello world"`.
/// The pinned OTP: Unicode casefold.
#[test]
fn casefold_uppercase_ascii() {
    let vm = build_vm();
    assert_str(
        &vm,
        "casefold_upper",
        "casefold",
        &[str_term("HELLO WORLD")],
        expect_str("hello world"),
    );
}

/// `string:casefold("Hello")` -> `"hello"`.
#[test]
fn casefold_mixed_case() {
    let vm = build_vm();
    assert_str(
        &vm,
        "casefold_mixed",
        "casefold",
        &[str_term("Hello")],
        expect_str("hello"),
    );
}

/// German sharp-s (U+00DF = 223) casefolds to "ss".
/// The pinned OTP: `string:casefold([223])` -> `"ss"`.
#[test]
fn casefold_sharp_s_to_ss() {
    let vm = build_vm();
    // U+00DF LATIN SMALL LETTER SHARP S casefolds to two chars: "ss".
    assert_str(
        &vm,
        "casefold_sharp_s",
        "casefold",
        &[cps(&[223])],
        expect_str("ss"),
    );
}

// ---------------------------------------------------------------------------
// string:reverse/1
// ---------------------------------------------------------------------------

/// `string:reverse("hello")` -> `"olleh"`.
/// OTP 29.0.5: list input -> list output reversed.
#[test]
fn reverse_list() {
    let vm = build_vm();
    assert_str(
        &vm,
        "reverse_list",
        "reverse",
        &[str_term("hello")],
        expect_str("olleh"),
    );
}

/// `string:reverse(<<"hello">>)` -> `"olleh"` (charlist, NOT a binary).
/// The pinned OTP: binary input produces a charlist output.
#[test]
fn reverse_binary_produces_charlist() {
    let vm = build_vm();
    // OTP: "olleh" (a charlist), not <<"olleh">>
    assert_str(
        &vm,
        "reverse_bin",
        "reverse",
        &[bin("hello")],
        expect_str("olleh"),
    );
}

// ---------------------------------------------------------------------------
// string:equal/2,3,4
// ---------------------------------------------------------------------------

/// `string:equal("hello", "hello")` -> `true`.
#[test]
fn equal_same_strings() {
    let vm = build_vm();
    assert_str(
        &vm,
        "equal_same",
        "equal",
        &[str_term("hello"), str_term("hello")],
        expect_atom("true"),
    );
}

/// `string:equal("HELLO", "hello")` -> `false`.
/// Case-sensitive by default.
#[test]
fn equal_case_sensitive_default() {
    let vm = build_vm();
    assert_str(
        &vm,
        "equal_case_diff",
        "equal",
        &[str_term("HELLO"), str_term("hello")],
        expect_atom("false"),
    );
}

/// `string:equal("HELLO", "hello", true)` -> `true`.
/// The pinned OTP: case-insensitive comparison via casefold.
#[test]
fn equal_case_insensitive() {
    let vm = build_vm();
    assert_str(
        &vm,
        "equal_case_insensitive",
        "equal",
        &[str_term("HELLO"), str_term("hello"), atom("true")],
        expect_atom("true"),
    );
}

// ---------------------------------------------------------------------------
// string:next_grapheme/1 -- returns an improper list [Cluster|Rest]
// ---------------------------------------------------------------------------

/// `string:next_grapheme("hello")` -> the whole string as an improper list head.
/// The pinned OTP: `string:next_grapheme("hello")` -> `"hello"` (the whole string,
/// since "h" is a single grapheme and the rest is the tail).
///
/// Actually OTP 29.0.5 returns the WHOLE string unchanged for ASCII input because
/// `next_grapheme` returns `[Grapheme | Rest]` as an improper list in the sense
/// that it is NOT splitting -- it produces the full string with the first grapheme
/// extractable.
///
/// Real probe: `string:next_grapheme("hello")` -> `"hello"` (the list [104,101,108,108,111]).
/// Probe with combining: `string:next_grapheme([101,769,104])` -> `[[101,769],104]`.
///
/// Note: `next_grapheme` on a charlist returns a list where the FIRST element is
/// either an integer (single-codepoint grapheme) or a list (multi-codepoint cluster),
/// and the rest is the tail. For plain ASCII: returns `[H|T]` which as a charlist
/// prints as the full string.
///
/// This test pins the combining-char shape since it is non-obvious.
#[test]
fn next_grapheme_combining_char() {
    let vm = build_vm();
    // e + combining acute + h: first grapheme is [101,769], rest is [104].
    // The pinned OTP: `string:next_grapheme([101, 769, 104, 101])` -> `[[101,769],104,101]`.
    let got = run_terms(&vm, "next_grapheme", &[cps(&[101, 769, 104, 101])])
        .unwrap_or_else(|e| panic!("[next_grapheme_combining] raised: {e:?}"));

    // The return is [[101,769],104,101] -- a proper list with first element being
    // a 2-element list.
    let got_e = to_expect(&got);
    let expected = expect_list(vec![
        expect_list(vec![expect_int(101), expect_int(769)]),
        expect_int(104),
        expect_int(101),
    ]);
    assert_eq!(
        got_e, expected,
        "[next_grapheme_combining] string:next_grapheme diverged from the pinned OTP"
    );
}

// ---------------------------------------------------------------------------
// string:to_graphemes/1 -- covered in unicode_normalization_oracle but pin
// basic mixed binary/list chardata here for completeness.
// ---------------------------------------------------------------------------

/// `string:to_graphemes(<<"hello">>)` -> `"hello"` (charlist of graphemes).
/// OTP 29.0.5: binary input -> list of grapheme clusters; ASCII = list of ints.
#[test]
fn to_graphemes_binary_ascii() {
    let vm = build_vm();
    // OTP: "hello" = [104,101,108,108,111] -- simple ints for ASCII graphemes.
    assert_str(
        &vm,
        "to_graphemes_bin",
        "to_graphemes",
        &[bin("hello")],
        expect_str("hello"),
    );
}

// ---------------------------------------------------------------------------
// string:to_integer/1, string:to_float/1
// ---------------------------------------------------------------------------

/// `string:to_integer("42 rest")` -> `{42,"rest"}`.
/// OTP 29.0.5: returns `{Int, Rest}` or `{error, Reason}`.
#[test]
fn to_integer_basic() {
    let vm = build_vm();
    let got = run_terms(&vm, "to_integer", &[str_term("42 rest")])
        .unwrap_or_else(|e| panic!("[to_integer] raised: {e:?}"));
    let got_e = to_expect(&got);
    let expected = expect_tuple2(expect_int(42), expect_str(" rest"));
    assert_eq!(
        got_e, expected,
        "[to_integer] string:to_integer diverged from the pinned OTP"
    );
}

/// `string:to_float("1.25 rest")` -> `{1.25,"rest"}`.
/// OTP 29.0.5: returns `{Float, Rest}`.
/// Note: we compare the tuple shape (the float value comparison is done
/// separately as `Expect` doesn't model floats -- check via Rust f64 parse).
#[test]
fn to_float_basic() {
    let vm = build_vm();
    // The pinned OTP: `string:to_float("1.25 rest")` -> `{1.25," rest"}`.
    let got = run_terms(&vm, "to_float", &[str_term("1.25 rest")])
        .unwrap_or_else(|e| panic!("[to_float] raised: {e:?}"));
    // Got is a 2-tuple {1.25, " rest"}. Check the Rest part and Float tag.
    match &got {
        EtfTerm::Tuple(elems) => {
            assert_eq!(elems.len(), 2, "[to_float] expected 2-tuple");
            match &elems[0] {
                EtfTerm::Float(f) => {
                    // 1.25 is exactly representable in binary floating point.
                    assert!(
                        (f.value() - 1.25_f64).abs() < f64::EPSILON,
                        "[to_float] float value wrong: {f:?}"
                    );
                }
                other => panic!("[to_float] expected Float, got {other:?}"),
            }
            let rest_e = to_expect(&elems[1]);
            assert_eq!(rest_e, expect_str(" rest"), "[to_float] rest wrong");
        }
        other => panic!("[to_float] expected tuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// string:is_empty/1
// ---------------------------------------------------------------------------

/// `string:is_empty(<<>>)` -> `true`.
/// The pinned OTP: empty binary is empty.
#[test]
fn is_empty_binary_true() {
    let vm = build_vm();
    assert_str(
        &vm,
        "is_empty_empty_bin",
        "is_empty",
        &[bin("")],
        expect_atom("true"),
    );
}

/// `string:is_empty([])` -> `true`.
/// The pinned OTP: empty list is empty.
#[test]
fn is_empty_list_true() {
    let vm = build_vm();
    assert_str(
        &vm,
        "is_empty_empty_list",
        "is_empty",
        &[Term::Nil],
        expect_atom("true"),
    );
}

/// `string:is_empty(<<"hello">>)` -> `false`.
#[test]
fn is_empty_nonempty_false() {
    let vm = build_vm();
    assert_str(
        &vm,
        "is_empty_nonempty",
        "is_empty",
        &[bin("hello")],
        expect_atom("false"),
    );
}

// ---------------------------------------------------------------------------
// string: mixed chardata input
// ---------------------------------------------------------------------------

/// `string:length([<<"hel">>, "lo"])` -> `5`.
/// The pinned OTP: mixed chardata (binary + charlist) treated as one string.
#[test]
fn length_mixed_chardata() {
    let vm = build_vm();
    // Build [<<"hel">>, "lo"] -- a list where first element is a binary and
    // second is a charlist.
    let lo_chars = str_term("lo");
    let mixed = cons(bin("hel"), cons(lo_chars, Term::Nil));
    assert_str(&vm, "length_mixed", "length", &[mixed], expect_int(5));
}

/// `string:uppercase([<<"hel">>, "lo"])` -> `"HELLO"` (charlist).
/// The pinned OTP: mixed input produces charlist output.
#[test]
fn uppercase_mixed_chardata() {
    let vm = build_vm();
    let lo_chars = str_term("lo");
    let mixed = cons(bin("hel"), cons(lo_chars, Term::Nil));
    assert_str(
        &vm,
        "uppercase_mixed",
        "uppercase",
        &[mixed],
        expect_str("HELLO"),
    );
}

/// `string:trim([" ", <<"hello">>, " "])` -> `<<"hello">>`.
/// The pinned OTP: mixed chardata (string " " + binary <<"hello">> + string " ").
#[test]
fn trim_mixed_chardata() {
    let vm = build_vm();
    // Build [" ", <<"hello">>, " "]
    let sp = str_term(" ");
    let mixed = cons(sp.clone(), cons(bin("hello"), cons(sp, Term::Nil)));
    assert_str(&vm, "trim_mixed", "trim", &[mixed], expect_bin("hello"));
}

// ---------------------------------------------------------------------------
// string:slice/2,3 with grapheme clusters (non-ASCII)
// ---------------------------------------------------------------------------

/// `string:slice([101, 769, 104], 0, 1)` -> `[101,769]`.
/// The pinned OTP: slice of 1 grapheme from pos 0 gets the FULL cluster [e + combining acute].
#[test]
fn slice_unicode_grapheme_cluster() {
    let vm = build_vm();
    // [101, 769, 104] = e + combining acute + h
    let got = run_terms(&vm, "slice", &[cps(&[101, 769, 104]), int(0), int(1)])
        .unwrap_or_else(|e| panic!("[slice_gc] raised: {e:?}"));
    let got_e = to_expect(&got);
    // OTP: [101,769] -- the first grapheme cluster (two codepoints as one cluster)
    let expected = expect_list(vec![expect_int(101), expect_int(769)]);
    assert_eq!(
        got_e, expected,
        "[slice_gc] string:slice grapheme-cluster slice diverged from the pinned OTP"
    );
}

/// `string:slice([101, 769, 104], 1, 1)` -> `"h"` (i.e. `[104]`).
/// The pinned OTP: slice at pos 1 (SECOND grapheme cluster) gets `h`.
#[test]
fn slice_unicode_second_grapheme() {
    let vm = build_vm();
    assert_str(
        &vm,
        "slice_gc_2",
        "slice",
        &[cps(&[101, 769, 104]), int(1), int(1)],
        expect_str("h"),
    );
}
