//! Differential-discovery regression sweep for the `binary:` module surface
//! vs OTP 29.0.5. Every expected value in this file was probed directly against
//! the `mise.toml`-pinned OTP via `escript`; the cases pin the match/matches
//! tie-break, scope direction, split/replace, hex codec, `bin_to_list` ranges,
//! and the unsigned codec that the v0.6 `binary` differential sweep exercised.
//! See ADR 0008.
//!
//! Like `re_differential_sweep.rs`, this is a hand-written cross-surface battery
//! that drives the native BIFs through `BifTable` and asserts OTP ground truth
//! inline. Cases read as documentation: each block names the probe and the OTP
//! result.
//!
//! Real divergences found + FIXED while building this sweep (each has a
//! regression case below):
//!
//! 1. `matches`/`match` multi-pattern tie-break -- OTP is leftmost-LONGEST
//!    (the longest pattern starting at the leftmost position wins, regardless of
//!    declaration order). DREAM used `aho_corasick::MatchKind::LeftmostFirst`,
//!    which preferred the earliest-declared pattern:
//!    `matches(<<"xaby">>, [<<"a">>,<<"ab">>])` was `[{1,1}]`, OTP is `[{1,2}]`.
//!    (`matches_tie_break_*`, `match_tie_break_*`)
//! 2. `binary:longest_common_suffix([])` -- OTP raises `badarg` (same as
//!    `longest_common_prefix([])`); DREAM returned `0`. (`lcs_empty_is_badarg`)
//!
//! Newly implemented (were `undef` / unimplemented on the native surface, now
//! native + pinned here): `bin_to_list/2,3`, `encode_hex/1,2`, `decode_hex/1`.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Term builders
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"))
}
fn bin(s: &str) -> Term {
    Term::binary(s.as_bytes().to_vec())
}
fn binb(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}
fn int(n: i64) -> Term {
    Term::int(n)
}
fn tup(items: Vec<Term>) -> Term {
    Term::tuple(items)
}
fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term::cons(t, acc))
}
/// A `{scope, {Pos, Len}}` option term.
fn scope(pos: i64, len: i64) -> Term {
    tup(vec![atom("scope"), tup(vec![int(pos), int(len)])])
}

// ---------------------------------------------------------------------------
// Dispatch + decode
// ---------------------------------------------------------------------------

enum Outcome {
    Term(Term),
    Badarg,
}

fn call(t: &BifTable, m: &str, f: &str, ar: u32, args: &[Term]) -> Outcome {
    let r = t
        .lookup(m, f, ar)
        .unwrap_or_else(|| panic!("{m}:{f}/{ar} in BifTable"));
    match t.dispatch(r, args) {
        NativeOutcome::Return(term) => Outcome::Term(term),
        NativeOutcome::Except(e) => {
            assert_eq!(
                e.class.as_str(),
                "error",
                "{m}:{f}/{ar}: expected error-class exception"
            );
            assert!(
                matches!(e.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
                "{m}:{f}/{ar}: expected badarg, got {:?}",
                e.value
            );
            Outcome::Badarg
        }
        other => panic!("{m}:{f}/{ar} is synchronous; unexpected: {other:?}"),
    }
}

fn term_of(o: Outcome, label: &str) -> Term {
    match o {
        Outcome::Term(t) => t,
        Outcome::Badarg => panic!("{label}: expected a term, got badarg exception"),
    }
}

#[track_caller]
fn assert_term(t: &BifTable, m: &str, f: &str, ar: u32, args: &[Term], expected: Term) {
    let got = term_of(call(t, m, f, ar, args), &format!("{m}:{f}/{ar}"));
    assert_eq!(got, expected, "{m}:{f}/{ar} mismatch vs OTP");
}

#[track_caller]
fn assert_badarg(t: &BifTable, m: &str, f: &str, ar: u32, args: &[Term]) {
    match call(t, m, f, ar, args) {
        Outcome::Badarg => {}
        Outcome::Term(got) => panic!("{m}:{f}/{ar}: expected badarg, got {got:?}"),
    }
}

// ===========================================================================
// matches / match -- leftmost-LONGEST tie-break (DIVERGENCE 1, fixed)
// ===========================================================================

/// `matches` returns the LONGEST match at the leftmost start, independent of
/// pattern declaration order.
///
/// OTP 29.0.5:
///   binary:matches(<<"xaby">>, [<<"a">>, <<"ab">>]) -> [{1,2}]
///   binary:matches(<<"xaby">>, [<<"ab">>, <<"a">>]) -> [{1,2}]
/// A `LeftmostFirst` automaton would return `[{1,1}]` for the first ordering.
#[test]
fn matches_tie_break_is_leftmost_longest() {
    let t = BifTable::new();
    let want = list(vec![tup(vec![int(1), int(2)])]);
    assert_term(
        &t,
        "binary",
        "matches",
        2,
        &[bin("xaby"), list(vec![bin("a"), bin("ab")])],
        want.clone(),
    );
    assert_term(
        &t,
        "binary",
        "matches",
        2,
        &[bin("xaby"), list(vec![bin("ab"), bin("a")])],
        want,
    );
}

/// Overlapping prefixes: longest wins, then the scan resumes past it.
///
/// OTP: binary:matches(<<"xabcy">>, [<<"ab">>, <<"abc">>]) -> [{1,3}]
///      binary:matches(<<"xabcy">>, [<<"abc">>, <<"ab">>]) -> [{1,3}]
#[test]
fn matches_overlapping_prefixes_longest() {
    let t = BifTable::new();
    let want = list(vec![tup(vec![int(1), int(3)])]);
    assert_term(
        &t,
        "binary",
        "matches",
        2,
        &[bin("xabcy"), list(vec![bin("ab"), bin("abc")])],
        want.clone(),
    );
    assert_term(
        &t,
        "binary",
        "matches",
        2,
        &[bin("xabcy"), list(vec![bin("abc"), bin("ab")])],
        want,
    );
}

/// Nested same-start patterns: the longest pattern (`abcabc`) wins.
///
/// OTP: binary:matches(<<"abcabc">>, [<<"abc">>, <<"abcabc">>]) -> [{0,6}]
#[test]
fn matches_nested_same_start_longest() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "matches",
        2,
        &[bin("abcabc"), list(vec![bin("abc"), bin("abcabc")])],
        list(vec![tup(vec![int(0), int(6)])]),
    );
}

/// Non-overlapping repeated single pattern.
///
/// OTP: binary:matches(<<"aaaa">>, <<"aa">>) -> [{0,2},{2,2}]
///      binary:matches(<<"aaaaa">>, <<"aa">>) -> [{0,2},{2,2}]
#[test]
fn matches_non_overlapping_repeats() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "matches",
        2,
        &[bin("aaaa"), bin("aa")],
        list(vec![tup(vec![int(0), int(2)]), tup(vec![int(2), int(2)])]),
    );
    assert_term(
        &t,
        "binary",
        "matches",
        2,
        &[bin("aaaaa"), bin("aa")],
        list(vec![tup(vec![int(0), int(2)]), tup(vec![int(2), int(2)])]),
    );
}

/// `match` single result follows the same tie-break.
///
/// OTP: binary:match(<<"abcd">>, [<<"ab">>, <<"abc">>]) -> {0,3}
///      binary:match(<<"abcd">>, [<<"abc">>, <<"ab">>]) -> {0,3}
#[test]
fn match_tie_break_is_leftmost_longest() {
    let t = BifTable::new();
    let want = tup(vec![int(0), int(3)]);
    assert_term(
        &t,
        "binary",
        "match",
        2,
        &[bin("abcd"), list(vec![bin("ab"), bin("abc")])],
        want.clone(),
    );
    assert_term(
        &t,
        "binary",
        "match",
        2,
        &[bin("abcd"), list(vec![bin("abc"), bin("ab")])],
        want,
    );
}

/// `match` picks the leftmost START even when a later match is longer.
///
/// OTP: binary:match(<<"xxabyyab">>, [<<"ab">>, <<"yy">>]) -> {2,2}
#[test]
fn match_leftmost_start_wins() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "match",
        2,
        &[bin("xxabyyab"), list(vec![bin("ab"), bin("yy")])],
        tup(vec![int(2), int(2)]),
    );
}

/// Empty subject: `match` -> nomatch, `matches` -> [].
#[test]
fn match_empty_subject() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "match",
        2,
        &[bin(""), bin("a")],
        atom("nomatch"),
    );
    assert_term(
        &t,
        "binary",
        "matches",
        2,
        &[bin(""), bin("a")],
        Term::nil(),
    );
}

// ===========================================================================
// match / matches -- {scope, {Pos, Len}} direction (incl. negative Len)
// ===========================================================================

/// Positive scope window restricts the search.
///
/// OTP: binary:matches(<<"abcabcabc">>, <<"abc">>, [{scope,{0,6}}])
///      -> [{0,3},{3,3}]
#[test]
fn matches_scope_positive() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "matches",
        3,
        &[bin("abcabcabc"), bin("abc"), list(vec![scope(0, 6)])],
        list(vec![tup(vec![int(0), int(3)]), tup(vec![int(3), int(3)])]),
    );
}

/// Negative scope length counts backwards (`{5,-3}` == bytes `[2,5)`).
///
/// OTP: binary:match(<<"hello">>, <<"l">>, [{scope,{5,-3}}]) -> {2,1}
///      binary:match(<<"hello">>, <<"h">>, [{scope,{5,-3}}]) -> nomatch
#[test]
fn match_scope_negative_length_reverses() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "match",
        3,
        &[bin("hello"), bin("l"), list(vec![scope(5, -3)])],
        tup(vec![int(2), int(1)]),
    );
    assert_term(
        &t,
        "binary",
        "match",
        3,
        &[bin("hello"), bin("h"), list(vec![scope(5, -3)])],
        atom("nomatch"),
    );
}

/// Out-of-range scope is badarg.
///
/// OTP: binary:match(<<"ab">>, <<"a">>, [{scope,{0,5}}]) -> badarg
#[test]
fn match_scope_out_of_range_badarg() {
    let t = BifTable::new();
    assert_badarg(
        &t,
        "binary",
        "match",
        3,
        &[bin("ab"), bin("a"), list(vec![scope(0, 5)])],
    );
}

/// Normalizing the minimum signed length cannot negate it; OTP rejects the
/// impossible window with `badarg`.
#[test]
fn match_scope_minimum_length_is_badarg() {
    let t = BifTable::new();
    assert_badarg(
        &t,
        "binary",
        "match",
        3,
        &[bin("ab"), bin("a"), list(vec![scope(2, i64::MIN)])],
    );
}

// ===========================================================================
// split
// ===========================================================================

/// OTP: binary:split(<<"a,b,c">>, <<",">>, [global]) -> [<<"a">>,<<"b">>,<<"c">>]
#[test]
fn split_global() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "split",
        3,
        &[bin("a,b,c"), bin(","), list(vec![atom("global")])],
        list(vec![bin("a"), bin("b"), bin("c")]),
    );
}

/// `trim` drops a single trailing empty; `trim_all` drops all empties.
///
/// OTP: binary:split(<<"a,b,">>, <<",">>, [global,trim]) -> [<<"a">>,<<"b">>]
///      binary:split(<<",a,,b,">>, <<",">>, [global,trim_all])
///        -> [<<"a">>,<<"b">>]
#[test]
fn split_trim_variants() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "split",
        3,
        &[
            bin("a,b,"),
            bin(","),
            list(vec![atom("global"), atom("trim")]),
        ],
        list(vec![bin("a"), bin("b")]),
    );
    assert_term(
        &t,
        "binary",
        "split",
        3,
        &[
            bin(",a,,b,"),
            bin(","),
            list(vec![atom("global"), atom("trim_all")]),
        ],
        list(vec![bin("a"), bin("b")]),
    );
}

/// Scope restricts where split points are sought; bytes outside flow through.
///
/// OTP: binary:split(<<"a.b.c.d">>, <<".">>, [global,{scope,{0,3}}])
///      -> [<<"a">>,<<"b.c.d">>]
#[test]
fn split_scope() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "split",
        3,
        &[
            bin("a.b.c.d"),
            bin("."),
            list(vec![atom("global"), scope(0, 3)]),
        ],
        list(vec![bin("a"), bin("b.c.d")]),
    );
}

/// Empty subject splits to a single empty part.
///
/// OTP: binary:split(<<>>, <<",">>) -> [<<>>]
#[test]
fn split_empty_subject() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "split",
        2,
        &[bin(""), bin(",")],
        list(vec![bin("")]),
    );
}

/// Multi-pattern split.
///
/// OTP: binary:split(<<"a-b_c">>, [<<"-">>,<<"_">>], [global])
///      -> [<<"a">>,<<"b">>,<<"c">>]
#[test]
fn split_multi_pattern() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "split",
        3,
        &[
            bin("a-b_c"),
            list(vec![bin("-"), bin("_")]),
            list(vec![atom("global")]),
        ],
        list(vec![bin("a"), bin("b"), bin("c")]),
    );
}

/// Split also obeys leftmost-longest at the split point: the longer pattern
/// `XX` consumes both bytes, so the result is `[<<"a">>, <<"b">>]`, not a run
/// with an empty middle part.
///
/// OTP: binary:split(<<"aXXb">>, [<<"X">>,<<"XX">>], [global])
///      -> [<<"a">>,<<"b">>]
#[test]
fn split_leftmost_longest_pattern() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "split",
        3,
        &[
            bin("aXXb"),
            list(vec![bin("X"), bin("XX")]),
            list(vec![atom("global")]),
        ],
        list(vec![bin("a"), bin("b")]),
    );
}

// ===========================================================================
// replace
// ===========================================================================

/// OTP: binary:replace(<<"ababab">>, <<"a">>, <<"X">>, [global]) -> <<"XbXbXb">>
#[test]
fn replace_global() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "replace",
        4,
        &[
            bin("ababab"),
            bin("a"),
            bin("X"),
            list(vec![atom("global")]),
        ],
        bin("XbXbXb"),
    );
}

/// `{insert_replaced, 1}` splices matched bytes into the replacement.
///
/// OTP: binary:replace(<<"abc">>, <<"b">>, <<"[&]">>, [{insert_replaced,1}])
///      -> <<"a[b&]c">>
#[test]
fn replace_insert_replaced() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "replace",
        4,
        &[
            bin("abc"),
            bin("b"),
            bin("[&]"),
            list(vec![tup(vec![atom("insert_replaced"), int(1)])]),
        ],
        bin("a[b&]c"),
    );
}

/// Negative-length scope on replace.
///
/// OTP: binary:replace(<<"hello">>, <<"l">>, <<"L">>, [{scope,{5,-3}}])
///      -> <<"heLlo">>  (only the FIRST l in [2,5) is replaced, no global)
#[test]
fn replace_scope_negative() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "replace",
        4,
        &[bin("hello"), bin("l"), bin("L"), list(vec![scope(5, -3)])],
        bin("heLlo"),
    );
}

/// No match returns the subject unchanged.
///
/// OTP: binary:replace(<<"abc">>, <<"z">>, <<"X">>) -> <<"abc">>
#[test]
fn replace_no_match() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "replace",
        3,
        &[bin("abc"), bin("z"), bin("X")],
        bin("abc"),
    );
}

// ===========================================================================
// part / binary_part -- negative length & out-of-range
// ===========================================================================

/// OTP: binary:part(<<"hello">>, 5, -2) -> <<"lo">>
///      binary:part(<<"hello">>, 1, 3) -> <<"ell">>
///      binary:part(<<"hello">>, {1,3}) -> <<"ell">>
#[test]
fn part_negative_and_positive() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "part",
        3,
        &[bin("hello"), int(5), int(-2)],
        bin("lo"),
    );
    assert_term(
        &t,
        "binary",
        "part",
        3,
        &[bin("hello"), int(1), int(3)],
        bin("ell"),
    );
    assert_term(
        &t,
        "binary",
        "part",
        2,
        &[bin("hello"), tup(vec![int(1), int(3)])],
        bin("ell"),
    );
}

/// Out-of-range lengths are badarg.
///
/// OTP: binary:part(<<"hi">>, 0, 5) -> badarg
///      binary:part(<<"hi">>, 1, -5) -> badarg
#[test]
fn part_out_of_range_badarg() {
    let t = BifTable::new();
    assert_badarg(&t, "binary", "part", 3, &[bin("hi"), int(0), int(5)]);
    assert_badarg(&t, "binary", "part", 3, &[bin("hi"), int(1), int(-5)]);
}

/// `erlang:binary_part/3` shares the same semantics.
///
/// OTP: binary_part(<<"hello">>, 5, -2) -> <<"lo">>
#[test]
fn erlang_binary_part_negative() {
    let t = BifTable::new();
    assert_term(
        &t,
        "erlang",
        "binary_part",
        3,
        &[bin("hello"), int(5), int(-2)],
        bin("lo"),
    );
}

// ===========================================================================
// longest_common_prefix / suffix (DIVERGENCE 2 on suffix([]), fixed)
// ===========================================================================

/// OTP: binary:longest_common_prefix([<<"foobar">>,<<"foobaz">>]) -> 5
///      binary:longest_common_suffix([<<"foosuffix">>,<<"barsuffix">>]) -> 6
#[test]
fn longest_common_basic() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "longest_common_prefix",
        1,
        &[list(vec![bin("foobar"), bin("foobaz")])],
        int(5),
    );
    assert_term(
        &t,
        "binary",
        "longest_common_suffix",
        1,
        &[list(vec![bin("foosuffix"), bin("barsuffix")])],
        int(6),
    );
}

/// Single-element list returns that binary's length (prefix and suffix).
///
/// OTP: binary:longest_common_prefix([<<"abc">>]) -> 3
///      binary:longest_common_suffix([<<"abc">>]) -> 3
#[test]
fn longest_common_single_element() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "longest_common_prefix",
        1,
        &[list(vec![bin("abc")])],
        int(3),
    );
    assert_term(
        &t,
        "binary",
        "longest_common_suffix",
        1,
        &[list(vec![bin("abc")])],
        int(3),
    );
}

/// BOTH `longest_common_prefix([])` and `longest_common_suffix([])` are badarg
/// in OTP. DREAM previously returned `0` from suffix -- the fixed divergence.
///
/// OTP: binary:longest_common_prefix([]) -> ** badarg
///      binary:longest_common_suffix([]) -> ** badarg
#[test]
fn longest_common_empty_list_is_badarg() {
    let t = BifTable::new();
    assert_badarg(&t, "binary", "longest_common_prefix", 1, &[Term::nil()]);
    assert_badarg(&t, "binary", "longest_common_suffix", 1, &[Term::nil()]);
}

// ===========================================================================
// bin_to_list/{1,2,3} (newly native)
// ===========================================================================

/// OTP:
///   binary:bin_to_list(<<"erlang",0>>) -> [101,114,108,97,110,103,0]
///   binary:bin_to_list(<<"erlang">>, 1, 3) -> "rla" (= [114,108,97])
///   binary:bin_to_list(<<"erlang">>, 0, 6) -> "erlang"
///   binary:bin_to_list(<<"erlang">>, {1,3}) -> "rla"
#[test]
fn bin_to_list_ranges() {
    let t = BifTable::new();
    assert_term(
        &t,
        "binary",
        "bin_to_list",
        1,
        &[binb(b"erlang\0")],
        list(vec![
            int(101),
            int(114),
            int(108),
            int(97),
            int(110),
            int(103),
            int(0),
        ]),
    );
    assert_term(
        &t,
        "binary",
        "bin_to_list",
        3,
        &[bin("erlang"), int(1), int(3)],
        list(vec![int(114), int(108), int(97)]),
    );
    assert_term(
        &t,
        "binary",
        "bin_to_list",
        3,
        &[bin("erlang"), int(0), int(6)],
        list(vec![
            int(101),
            int(114),
            int(108),
            int(97),
            int(110),
            int(103),
        ]),
    );
    assert_term(
        &t,
        "binary",
        "bin_to_list",
        2,
        &[bin("erlang"), tup(vec![int(1), int(3)])],
        list(vec![int(114), int(108), int(97)]),
    );
}

/// Negative `Len` counts backwards; zero `Len` at an in-range `Pos` is `[]`.
///
/// OTP:
///   binary:bin_to_list(<<"erlang">>, 5, -3) -> "lan" (= [108,97,110])
///   binary:bin_to_list(<<"erlang">>, {5,-3}) -> "lan"
///   binary:bin_to_list(<<"erlang">>, 2, 0) -> []
///   binary:bin_to_list(<<"abc">>, 3, 0) -> []   (Pos == byte_size is valid)
#[test]
fn bin_to_list_negative_and_zero() {
    let t = BifTable::new();
    let lan = list(vec![int(108), int(97), int(110)]);
    assert_term(
        &t,
        "binary",
        "bin_to_list",
        3,
        &[bin("erlang"), int(5), int(-3)],
        lan.clone(),
    );
    assert_term(
        &t,
        "binary",
        "bin_to_list",
        2,
        &[bin("erlang"), tup(vec![int(5), int(-3)])],
        lan,
    );
    assert_term(
        &t,
        "binary",
        "bin_to_list",
        3,
        &[bin("erlang"), int(2), int(0)],
        Term::nil(),
    );
    assert_term(
        &t,
        "binary",
        "bin_to_list",
        3,
        &[bin("abc"), int(3), int(0)],
        Term::nil(),
    );
}

/// Out-of-range / bad arguments are badarg.
///
/// OTP:
///   binary:bin_to_list(<<"erlang">>, 5, 3) -> badarg
///   binary:bin_to_list(<<"abc">>, -1, 2) -> badarg
#[test]
fn bin_to_list_out_of_range_badarg() {
    let t = BifTable::new();
    assert_badarg(
        &t,
        "binary",
        "bin_to_list",
        3,
        &[bin("erlang"), int(5), int(3)],
    );
    assert_badarg(
        &t,
        "binary",
        "bin_to_list",
        3,
        &[bin("abc"), int(-1), int(2)],
    );
    assert_badarg(
        &t,
        "binary",
        "bin_to_list",
        3,
        &[bin("abc"), int(3), int(i64::MIN)],
    );
    assert_badarg(
        &t,
        "binary",
        "bin_to_list",
        2,
        &[bin("abc"), tup(vec![int(3), int(i64::MIN)])],
    );
}

// ===========================================================================
// encode_hex / decode_hex (newly native)
// ===========================================================================

/// `encode_hex/1` defaults to UPPERCASE.
///
/// OTP:
///   binary:encode_hex(<<"foo">>) -> <<"666F6F">>
///   binary:encode_hex(<<"foo">>, uppercase) -> <<"666F6F">>
///   binary:encode_hex(<<"foo">>, lowercase) -> <<"666f6f">>
///   binary:encode_hex(<<255>>, lowercase) -> <<"ff">>
///   binary:encode_hex(<<>>) -> <<>>
#[test]
fn encode_hex_cases() {
    let t = BifTable::new();
    assert_term(&t, "binary", "encode_hex", 1, &[bin("foo")], bin("666F6F"));
    assert_term(
        &t,
        "binary",
        "encode_hex",
        2,
        &[bin("foo"), atom("uppercase")],
        bin("666F6F"),
    );
    assert_term(
        &t,
        "binary",
        "encode_hex",
        2,
        &[bin("foo"), atom("lowercase")],
        bin("666f6f"),
    );
    assert_term(
        &t,
        "binary",
        "encode_hex",
        2,
        &[binb(&[255]), atom("lowercase")],
        bin("ff"),
    );
    assert_term(&t, "binary", "encode_hex", 1, &[bin("")], bin(""));
}

/// Bad case atom and non-binary subject are badarg.
///
/// OTP:
///   binary:encode_hex(<<"x">>, mixed) -> badarg
///   binary:encode_hex(foo) -> badarg
#[test]
fn encode_hex_badarg() {
    let t = BifTable::new();
    assert_badarg(&t, "binary", "encode_hex", 2, &[bin("x"), atom("mixed")]);
    assert_badarg(&t, "binary", "encode_hex", 1, &[atom("foo")]);
}

/// `decode_hex` accepts upper, lower, and mixed case.
///
/// OTP:
///   binary:decode_hex(<<"666f6f">>) -> <<"foo">>
///   binary:decode_hex(<<"666F6F">>) -> <<"foo">>
///   binary:decode_hex(<<"6A6f">>) -> <<"jo">>
///   binary:decode_hex(<<>>) -> <<>>
#[test]
fn decode_hex_cases() {
    let t = BifTable::new();
    assert_term(&t, "binary", "decode_hex", 1, &[bin("666f6f")], bin("foo"));
    assert_term(&t, "binary", "decode_hex", 1, &[bin("666F6F")], bin("foo"));
    assert_term(&t, "binary", "decode_hex", 1, &[bin("6A6f")], bin("jo"));
    assert_term(&t, "binary", "decode_hex", 1, &[bin("")], bin(""));
}

/// Odd length and non-hex characters are badarg.
///
/// OTP:
///   binary:decode_hex(<<"A">>) -> badarg
///   binary:decode_hex(<<"abc">>) -> badarg
///   binary:decode_hex(<<"zz">>) -> badarg
///   binary:decode_hex(<<"6g">>) -> badarg
#[test]
fn decode_hex_badarg() {
    let t = BifTable::new();
    assert_badarg(&t, "binary", "decode_hex", 1, &[bin("A")]);
    assert_badarg(&t, "binary", "decode_hex", 1, &[bin("abc")]);
    assert_badarg(&t, "binary", "decode_hex", 1, &[bin("zz")]);
    assert_badarg(&t, "binary", "decode_hex", 1, &[bin("6g")]);
}

/// Round-trip: `decode_hex(encode_hex(X)) == X` for both cases.
///
/// OTP: binary:decode_hex(binary:encode_hex(<<"hello">>)) -> <<"hello">>
#[test]
fn hex_round_trip() {
    let t = BifTable::new();
    let upper = term_of(
        call(&t, "binary", "encode_hex", 1, &[bin("hello")]),
        "encode_hex/1",
    );
    assert_term(&t, "binary", "decode_hex", 1, &[upper], bin("hello"));
    let lower = term_of(
        call(
            &t,
            "binary",
            "encode_hex",
            2,
            &[bin("hello"), atom("lowercase")],
        ),
        "encode_hex/2",
    );
    assert_term(&t, "binary", "decode_hex", 1, &[lower], bin("hello"));
}

// ===========================================================================
// encode_unsigned / decode_unsigned -- endianness + zero
// ===========================================================================

/// OTP:
///   binary:encode_unsigned(0) -> <<0>>
///   binary:encode_unsigned(256, little) -> <<0,1>>
///   binary:decode_unsigned(<<0,1>>, little) -> 256
///   binary:decode_unsigned(<<>>) -> 0
#[test]
fn unsigned_codec() {
    let t = BifTable::new();
    assert_term(&t, "binary", "encode_unsigned", 1, &[int(0)], binb(&[0]));
    assert_term(
        &t,
        "binary",
        "encode_unsigned",
        2,
        &[int(256), atom("little")],
        binb(&[0, 1]),
    );
    assert_term(
        &t,
        "binary",
        "decode_unsigned",
        2,
        &[binb(&[0, 1]), atom("little")],
        int(256),
    );
    assert_term(&t, "binary", "decode_unsigned", 1, &[bin("")], int(0));
}

// ===========================================================================
// copy / first / last / at / referenced_byte_size
// ===========================================================================

/// OTP:
///   binary:copy(<<"ab">>, 3) -> <<"ababab">>
///   binary:copy(<<"ab">>, 0) -> <<>>
///   binary:first(<<"abc">>) -> 97
///   binary:last(<<"abc">>) -> 99
///   binary:at(<<"abc">>, 1) -> 98
///   binary:at(<<"abc">>, 5) -> badarg
///   binary:referenced_byte_size(<<"hello">>) -> 5
#[test]
fn small_accessors() {
    let t = BifTable::new();
    assert_term(&t, "binary", "copy", 2, &[bin("ab"), int(3)], bin("ababab"));
    assert_term(&t, "binary", "copy", 2, &[bin("ab"), int(0)], bin(""));
    assert_term(&t, "binary", "first", 1, &[bin("abc")], int(97));
    assert_term(&t, "binary", "last", 1, &[bin("abc")], int(99));
    assert_term(&t, "binary", "at", 2, &[bin("abc"), int(1)], int(98));
    assert_badarg(&t, "binary", "at", 2, &[bin("abc"), int(5)]);
    assert_term(
        &t,
        "binary",
        "referenced_byte_size",
        1,
        &[bin("hello")],
        int(5),
    );
}
