//! Differential-discovery regression sweep for the `re:` module surface vs
//! OTP 29.0.5 (PCRE2). Every expected value in this file was probed directly
//! against the `mise.toml`-pinned OTP via `escript`; the cases pin the option-
//! handling, capture-mode, anchoring, unicode, split, and replace semantics
//! that the v0.6 `re` differential sweep exercised. See ADR 0008.
//!
//! Unlike `re_oracle.rs` (a TOML-driven `re:run/3`-only battery focused on the
//! PCRE constructs the prior RE2 engine could not express), this file is a
//! hand-written cross-surface battery that also covers `re:compile/2`,
//! `re:replace/4`, `re:split/3`, and `re:inspect/2`, plus the OTP error
//! contracts (`badarg` on a bad `{offset, N}` or invalid-UTF-8 `unicode`
//! subject). Cases are written to read as documentation: each block names the
//! probe and the OTP ground truth inline.
//!
//! Four real divergences were found and FIXED while building this sweep
//! (each has a regression case below):
//!
//! 1. `{offset, N}` past the subject end, or negative -- OTP raises `badarg`;
//!    DREAM had degraded to `nomatch` / a wrong match. (`offset_*_badarg`)
//! 2. `firstline` -- OTP requires the match to START before the first newline
//!    (the span may continue past it); DREAM's old `(?m)\A` prefix both over-
//!    and under-anchored. (`firstline_*`)
//! 3. `unicode` with an invalid-UTF-8 subject/pattern -- OTP raises `badarg`
//!    (run/replace/split) or returns a `{error, _}` tuple (compile); DREAM had
//!    latin1-decoded and matched. (`unicode_bad_utf8_*`)
//! 4. `re:inspect(MP, namelist)` -- OTP/PCRE2 reports names SORTED; DREAM had
//!    reported them in declaration order. (`inspect_namelist_is_sorted`)
//!
//! A second deep-PCRE sweep round found and FIXED six more divergences:
//!
//! 5. `global` empty-match advance -- a zero-width match directly after a
//!    non-empty match was SUPPRESSED by `fancy_regex::captures_iter` (Rust's
//!    skip-adjacent-empty rule); OTP/PCRE report it.
//!    (`run_global_empty_match_advance`)
//! 6. `re:replace` `global` had the same empty-match suppression bug.
//!    (`replace_global_empty_match_advance`)
//! 7. `re:split` `group` option was unsupported (raised `badarg`); now wraps
//!    each split element + its sub-captures into a sublist. (`split_group_option`)
//! 8. `extended` (`/x`) dropped ESCAPED whitespace and rejected class
//!    whitespace (the `regex`-crate `ignore_whitespace` flag diverges from
//!    PCRE); DREAM now strips whitespace/comments itself.
//!    (`run_extended_whitespace_and_comments`)
//! 9. A genuinely bad inline pattern in `re:run/3` degraded to `nomatch`; OTP
//!    raises `error:badarg`. (`run_bad_inline_pattern_is_badarg`)
//! 10. `re:compile/2` with an unknown option returned `{error, badopt}`; OTP
//!     raises `error:badarg`. (`compile_error_shapes`)
//!
//! A third sweep round fixed the `{newline, Type}` BEAM-compat gap:
//!
//! 11. `{newline, anycrlf}` and `{newline, crlf}` silently used `lf` semantics
//!     (the option was discarded), so `(?m)^` failed to anchor after `\r` and
//!     `.+` wrongly matched past `\r`. `anycrlf` is now exact via the engine's
//!     `crlf` flag; `crlf` (strict) is approximated (residual gap: bare `\r`/
//!     `\n` also act as anchors; `.` excludes `\r` and `\n` unconditionally).
//!     `cr` and `any` are honest `notsup` (`{error, ...}` on compile, `nomatch`
//!     on run). (`newline_anycrlf_anchors_and_dot`, `newline_crlf_common_cases`,
//!     `newline_cr_and_any_are_notsup`)
//!
//! Two divergences are bounded + documented in `re.rs` (not "fixed"): the
//! `anchored`+`global` re-anchor behaviour, and a named `\g{name}` ref in a
//! `re:replace` REPLACEMENT (OTP crashes there; DREAM does not). They are
//! asserted at their DREAM-defined values below with an OTP-evidence comment.
//!
//! A pure-Rust closure sweep (w17) then closed more residue against OTP 29.0.5
//! (each has a `#[test]` in the "Pure-Rust PCRE2-residue closures" block below):
//!
//! 12. `\R` (any-newline) is native in fancy-regex and matches OTP's default
//!     `bsr_unicode` set exactly (the prior "notsup" label was stale).
//! 13. `bsr_anycrlf`/`bsr_unicode` were discarded; now honoured (`bsr_anycrlf`
//!     rewrites `\R` -> `(?>\r\n|[\r\n])`).
//! 14. Default `$` and `\Z` were `\z` (absolute end) but OTP matches before a
//!     single trailing newline too; rewritten to `(?=\n?\z)`. Closed a common
//!     `Foo$` on `"Foo\n"` divergence.
//! 15. `dollar_endonly` was discarded; now honoured (suppresses the #14 rewrite).
//!
//! Engine-limitation residue (filed in `docs/process/backlog.md` #95, NOT
//! fixed -- the genuinely-C-only libpcre2 remainder): PCRE2 recursion `(?R)` /
//! DEFINE / subroutine calls; `\X` grapheme clusters (honest `{error,_}`/badarg,
//! never a silent mismatch); `{newline, cr|any}` (honest notsup; `lf`/`anycrlf`
//! exact, `crlf`-approx); `dupnames` (accepted-and-discarded); and PCRE2
//! compile-error MESSAGE wording / exact byte positions (the `{error, {Charlist,
//! Pos}}` SHAPE matches, but a non-PCRE2 engine cannot reproduce PCRE2's exact
//! strings).

#[path = "support/env_bif.rs"]
mod env_bif;

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprOwned, ReprView, Term};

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
fn capture(spec: Term, ty: &str) -> Term {
    tup(vec![atom("capture"), spec, atom(ty)])
}
fn ret(ty: &str) -> Term {
    tup(vec![atom("return"), atom(ty)])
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

fn run(t: &BifTable, subj: Term, re: Term, opts: Term) -> Outcome {
    call(t, "re", "run", 3, &[subj, re, opts])
}
fn replace(t: &BifTable, subj: Term, re: Term, rep: Term, opts: Term) -> Outcome {
    call(t, "re", "replace", 4, &[subj, re, rep, opts])
}
fn split(t: &BifTable, subj: Term, re: Term, opts: Term) -> Outcome {
    call(t, "re", "split", 3, &[subj, re, opts])
}
fn compile_outcome(re: Term, opts: Term) -> Outcome {
    match env_bif::call("re", "compile", 2, &[re, opts]) {
        NativeOutcome::Return(term) => Outcome::Term(term),
        NativeOutcome::Except(e) => {
            assert_eq!(
                e.class.as_str(),
                "error",
                "re:compile/2 must raise an error-class exception"
            );
            Outcome::Badarg
        }
        other => panic!("re:compile/2 is synchronous; unexpected: {other:?}"),
    }
}

fn compile(_t: &BifTable, re: Term, opts: Term) -> Term {
    term_of(compile_outcome(re, opts), "compile")
}

// ---------------------------------------------------------------------------
// Result decoders
// ---------------------------------------------------------------------------

fn is_atom(t: &Term, name: &str) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == name)
}

fn proper_list(t: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(h, tl) => {
                out.push(h);
                cur = tl;
            }
            other => panic!(
                "expected proper list, got tail {:?}",
                Term::from_repr_owned(other)
            ),
        }
    }
    out
}

/// Decode an `iodata()` term (proper or improper binary-tailed list of
/// binaries / bytes, or a bare binary) to a flat byte vector. Mirrors
/// `erlang:iolist_to_binary/1` for the shapes `re:replace`'s default `iodata`
/// return produces.
fn flatten_iodata(t: &Term) -> Vec<u8> {
    fn go(t: &Term, out: &mut Vec<u8>) {
        match t.view() {
            ReprView::Nil => {}
            ReprView::Binary(b) => out.extend_from_slice(b),
            ReprView::Int(n) => out.push(n as u8),
            ReprView::Cons(_, _) => {
                let mut cur = t.clone();
                loop {
                    match cur.into_repr_owned() {
                        ReprOwned::Nil => break,
                        ReprOwned::Cons(h, tl) => {
                            go(&h, out);
                            cur = tl;
                        }
                        other => {
                            go(&Term::from_repr_owned(other), out);
                            break;
                        }
                    }
                }
            }
            _ => panic!("not iodata: {t:?}"),
        }
    }
    let mut out = Vec::new();
    go(t, &mut out);
    out
}

fn decode_bin(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => panic!("expected binary, got {t:?}"),
    }
}

fn decode_charlist(t: &Term) -> String {
    proper_list(t)
        .iter()
        .map(|c| match c.view() {
            ReprView::Int(n) => char::from_u32(n as u32).expect("codepoint"),
            _ => panic!("charlist element not int: {c:?}"),
        })
        .collect()
}

fn decode_span(t: &Term) -> (i64, i64) {
    match t.view() {
        ReprView::Tuple(es) if es.len() == 2 => match (es[0].view(), es[1].view()) {
            (ReprView::Int(s), ReprView::Int(l)) => (s, l),
            _ => panic!("span elems not ints: {t:?}"),
        },
        _ => panic!("expected {{Start,Length}}, got {t:?}"),
    }
}

/// `{match, Captures}` -> the `Captures` list element.
fn match_caps(o: Outcome, label: &str) -> Term {
    let t = term_of(o, label);
    match t.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "match") => es[1].clone(),
        _ => panic!("{label}: expected {{match, _}}, got {t:?}"),
    }
}

// Assertion helpers ---------------------------------------------------------

fn assert_nomatch(o: Outcome, label: &str) {
    let t = term_of(o, label);
    assert!(
        is_atom(&t, "nomatch"),
        "{label}: expected nomatch, got {t:?}"
    );
}

fn assert_match_atom(o: Outcome, label: &str) {
    let t = term_of(o, label);
    assert!(
        is_atom(&t, "match"),
        "{label}: expected bare `match`, got {t:?}"
    );
}

fn assert_spans(o: Outcome, label: &str, want: &[(i64, i64)]) {
    let caps = match_caps(o, label);
    let got: Vec<(i64, i64)> = proper_list(&caps).iter().map(decode_span).collect();
    assert_eq!(got, want, "{label}: index-span mismatch");
}

fn assert_binaries(o: Outcome, label: &str, want: &[&[u8]]) {
    let caps = match_caps(o, label);
    let got: Vec<Vec<u8>> = proper_list(&caps).iter().map(decode_bin).collect();
    let want: Vec<Vec<u8>> = want.iter().map(|b| b.to_vec()).collect();
    assert_eq!(got, want, "{label}: binary-capture mismatch");
}

fn assert_lists(o: Outcome, label: &str, want: &[&str]) {
    let caps = match_caps(o, label);
    let got: Vec<String> = proper_list(&caps).iter().map(decode_charlist).collect();
    assert_eq!(got, want, "{label}: list-capture mismatch");
}

fn assert_global_spans(o: Outcome, label: &str, want: &[Vec<(i64, i64)>]) {
    let outer = match_caps(o, label);
    let got: Vec<Vec<(i64, i64)>> = proper_list(&outer)
        .iter()
        .map(|inner| proper_list(inner).iter().map(decode_span).collect())
        .collect();
    assert_eq!(got, want, "{label}: global-index mismatch");
}

fn assert_split(o: Outcome, label: &str, want: &[&[u8]]) {
    let t = term_of(o, label);
    let got: Vec<Vec<u8>> = proper_list(&t).iter().map(decode_bin).collect();
    let want: Vec<Vec<u8>> = want.iter().map(|b| b.to_vec()).collect();
    assert_eq!(got, want, "{label}: split mismatch");
}

fn assert_replace_bytes(o: Outcome, label: &str, want: &[u8]) {
    let t = term_of(o, label);
    assert_eq!(flatten_iodata(&t), want, "{label}: replace bytes mismatch");
}

fn assert_badarg(o: Outcome, label: &str) {
    match o {
        Outcome::Badarg => {}
        Outcome::Term(t) => panic!("{label}: expected badarg, got term {t:?}"),
    }
}

// ===========================================================================
// re:run/3 -- capture modes
// ===========================================================================

#[test]
fn run_capture_modes() {
    let t = BifTable::new();
    // re:run("abc123","(\\d+)",[{capture,all,index}])   -> {match,[{3,3},{3,3}]}
    assert_spans(
        run(
            &t,
            bin("abc123"),
            bin(r"(\d+)"),
            list(vec![capture(atom("all"), "index")]),
        ),
        "cap_all_index",
        &[(3, 3), (3, 3)],
    );
    // {capture,first,index}                             -> {match,[{3,3}]}
    assert_spans(
        run(
            &t,
            bin("abc123"),
            bin(r"(\d+)"),
            list(vec![capture(atom("first"), "index")]),
        ),
        "cap_first_index",
        &[(3, 3)],
    );
    // re:run("abc","(a)(b)(c)",[{capture,all_but_first,index}]) -> {match,[{0,1},{1,1},{2,1}]}
    assert_spans(
        run(
            &t,
            bin("abc"),
            bin("(a)(b)(c)"),
            list(vec![capture(atom("all_but_first"), "index")]),
        ),
        "cap_all_but_first",
        &[(0, 1), (1, 1), (2, 1)],
    );
    // {capture,none}                                    -> match  (bare atom)
    assert_match_atom(
        run(
            &t,
            bin("abc123"),
            bin(r"(\d+)"),
            list(vec![capture(atom("none"), "index")]),
        ),
        "cap_none",
    );
    // {capture,all,binary}                              -> {match,[<<"123">>,<<"123">>]}
    assert_binaries(
        run(
            &t,
            bin("abc123"),
            bin(r"(\d+)"),
            list(vec![capture(atom("all"), "binary")]),
        ),
        "cap_all_binary",
        &[b"123", b"123"],
    );
    // {capture,all,list}                                -> {match,["123","123"]}
    assert_lists(
        run(
            &t,
            bin("abc123"),
            bin(r"(\d+)"),
            list(vec![capture(atom("all"), "list")]),
        ),
        "cap_all_list",
        &["123", "123"],
    );
    // Named captures by name list (binary):
    // re:run("2024-01","(?<y>\\d+)-(?<m>\\d+)",[{capture,[y,m],binary}]) -> [<<"2024">>,<<"01">>]
    assert_binaries(
        run(
            &t,
            bin("2024-01"),
            bin(r"(?<y>\d+)-(?<m>\d+)"),
            list(vec![capture(list(vec![atom("y"), atom("m")]), "binary")]),
        ),
        "cap_named_binary",
        &[b"2024", b"01"],
    );
    // {capture,[y,m],index}                             -> {match,[{0,4},{5,2}]}
    assert_spans(
        run(
            &t,
            bin("2024-01"),
            bin(r"(?<y>\d+)-(?<m>\d+)"),
            list(vec![capture(list(vec![atom("y"), atom("m")]), "index")]),
        ),
        "cap_named_index",
        &[(0, 4), (5, 2)],
    );
    // Capture name given as a BINARY identifier:
    // re:run("2024","(?<y>\\d+)",[{capture,[<<"y">>],binary}]) -> [<<"2024">>]
    assert_binaries(
        run(
            &t,
            bin("2024"),
            bin(r"(?<y>\d+)"),
            list(vec![capture(list(vec![binb(b"y")]), "binary")]),
        ),
        "cap_name_binary_id",
        &[b"2024"],
    );
    // all_names -> SORTED name order, not declaration order:
    // re:run("2024-01","(?<y>\\d+)-(?<m>\\d+)",[{capture,all_names,binary}]) -> [<<"01">>,<<"2024">>]
    assert_binaries(
        run(
            &t,
            bin("2024-01"),
            bin(r"(?<y>\d+)-(?<m>\d+)"),
            list(vec![capture(atom("all_names"), "binary")]),
        ),
        "cap_all_names_sorted",
        &[b"01", b"2024"],
    );
    // Capture by index list:
    // re:run("abcd","(a)(b)(c)(d)",[{capture,[2,4],binary}]) -> [<<"b">>,<<"d">>]
    assert_binaries(
        run(
            &t,
            bin("abcd"),
            bin("(a)(b)(c)(d)"),
            list(vec![capture(list(vec![int(2), int(4)]), "binary")]),
        ),
        "cap_index_list",
        &[b"b", b"d"],
    );
    // Unmatched optional group -> {-1,0} index / <<>> binary:
    // re:run("ac","(a)(b)?(c)",[{capture,all,index}]) -> [{0,2},{0,1},{-1,0},{1,1}]
    assert_spans(
        run(
            &t,
            bin("ac"),
            bin("(a)(b)?(c)"),
            list(vec![capture(atom("all"), "index")]),
        ),
        "cap_unmatched_index",
        &[(0, 2), (0, 1), (-1, 0), (1, 1)],
    );
    assert_binaries(
        run(
            &t,
            bin("ac"),
            bin("(a)(b)?(c)"),
            list(vec![capture(atom("all"), "binary")]),
        ),
        "cap_unmatched_binary",
        &[b"ac", b"a", b"", b"c"],
    );
    // Out-of-range / unknown capture key -> empty binary (NOT an error):
    // re:run("abc","(a)",[{capture,[5],binary}])    -> {match,[<<>>]}
    // re:run("abc","(a)",[{capture,[nope],binary}]) -> {match,[<<>>]}
    assert_binaries(
        run(
            &t,
            bin("abc"),
            bin("(a)"),
            list(vec![capture(list(vec![int(5)]), "binary")]),
        ),
        "cap_index_oob",
        &[b""],
    );
    assert_binaries(
        run(
            &t,
            bin("abc"),
            bin("(a)"),
            list(vec![capture(list(vec![atom("nope")]), "binary")]),
        ),
        "cap_bad_name",
        &[b""],
    );
}

// ===========================================================================
// re:run/3 -- trailing non-participating capture groups are TRUNCATED
// ===========================================================================

/// PCRE2 (and thus OTP `re`) size the captured-group list at
/// `1 + the highest-numbered group that participated in the match`. A trailing
/// optional group that did not participate is dropped entirely, NOT emitted as
/// an unmatched placeholder. A non-participating group that sits *below* a
/// higher participating group is still emitted as the placeholder.
///
/// DREAM previously reported every group up to `caps.len()`, so trailing
/// optional groups leaked through as `[]`/`<<>>`/`{-1,0}`. That broke rebar3:
/// `rebar_utils:version_tuple("29")` runs `re:run("29","R?(\\d+)...(\\d+)?...")`
/// and pattern-matches the result list arity to pick a clause, then
/// `list_to_integer([])` raised `badarg` on the spurious trailing `[]`. All
/// expectations below are the OTP 29.0.5 oracle.
#[test]
fn run_trailing_nonparticipating_groups_truncated() {
    let t = BifTable::new();
    // re:run("29","R?(\\d+)B?.?-?(\\d+)?.?-?(\\d+)?",[{capture,all,list}])
    //   -> {match,["29","29"]}   (groups 2 and 3 did not participate -> dropped)
    // This is the exact rebar_utils:version_tuple/1 shape.
    assert_lists(
        run(
            &t,
            bin("29"),
            bin(r"R?(\d+)B?.?-?(\d+)?.?-?(\d+)?"),
            list(vec![capture(atom("all"), "list")]),
        ),
        "version_tuple_29",
        &["29", "29"],
    );
    // re:run("29.0.5", same RE) -> all three groups participate, none dropped.
    assert_lists(
        run(
            &t,
            bin("29.0.5"),
            bin(r"R?(\d+)B?.?-?(\d+)?.?-?(\d+)?"),
            list(vec![capture(atom("all"), "list")]),
        ),
        "version_tuple_29_0_1",
        &["29.0.5", "29", "0", "5"],
    );
    // Two trailing optional groups dropped; whole match + group 1 + group 2 kept.
    // re:run("ab","(a)(b)(c)?(d)?",[{capture,all,list}]) -> {match,["ab","a","b"]}
    assert_lists(
        run(
            &t,
            bin("ab"),
            bin("(a)(b)(c)?(d)?"),
            list(vec![capture(atom("all"), "list")]),
        ),
        "trailing_two_dropped",
        &["ab", "a", "b"],
    );
    // A MIDDLE non-participating group is KEPT (a higher group participated).
    // re:run("ab","(a)(x)?(b)",[{capture,all,list}]) -> {match,["ab","a",[],"b"]}
    assert_lists(
        run(
            &t,
            bin("ab"),
            bin("(a)(x)?(b)"),
            list(vec![capture(atom("all"), "list")]),
        ),
        "middle_kept",
        &["ab", "a", "", "b"],
    );
    // No group participates: only the whole match (group 0) survives.
    // re:run("","(a)?(b)?",[{capture,all,list}]) -> {match,[[]]}  (just group 0)
    assert_lists(
        run(
            &t,
            bin(""),
            bin("(a)?(b)?"),
            list(vec![capture(atom("all"), "list")]),
        ),
        "no_group_participates",
        &[""],
    );
    // all_but_first follows the same truncation: trailing dropped, group 0 elided.
    // re:run("ab","(a)(b)(c)?",[{capture,all_but_first,list}]) -> {match,["a","b"]}
    assert_lists(
        run(
            &t,
            bin("ab"),
            bin("(a)(b)(c)?"),
            list(vec![capture(atom("all_but_first"), "list")]),
        ),
        "all_but_first_trailing_dropped",
        &["a", "b"],
    );
    // Index + binary capture-type variants of the truncation (no trailing slots).
    // re:run("ab","(a)(b)(c)?(d)?",[{capture,all,index}]) -> [{0,2},{0,1},{1,1}]
    assert_spans(
        run(
            &t,
            bin("ab"),
            bin("(a)(b)(c)?(d)?"),
            list(vec![capture(atom("all"), "index")]),
        ),
        "trailing_dropped_index",
        &[(0, 2), (0, 1), (1, 1)],
    );
    // re:run("ab","(a)(b)(c)?(d)?",[{capture,all,binary}]) -> [<<"ab">>,<<"a">>,<<"b">>]
    assert_binaries(
        run(
            &t,
            bin("ab"),
            bin("(a)(b)(c)?(d)?"),
            list(vec![capture(atom("all"), "binary")]),
        ),
        "trailing_dropped_binary",
        &[b"ab", b"a", b"b"],
    );
    // An EXPLICIT index capture beyond the participating groups is still
    // honoured as a placeholder (the user asked for it by number) -- truncation
    // only applies to the `all`/`all_but_first` modes.
    // re:run("ab","(a)(b)(c)?",[{capture,[4],binary}]) -> {match,[<<>>]}
    assert_binaries(
        run(
            &t,
            bin("ab"),
            bin("(a)(b)(c)?"),
            list(vec![capture(list(vec![int(4)]), "binary")]),
        ),
        "explicit_index_beyond_participating",
        &[b""],
    );
}

// ===========================================================================
// re:run/3 -- global + offset
// ===========================================================================

#[test]
fn run_global_and_offset() {
    let t = BifTable::new();
    // re:run("a1b2c3","\\d",[global,{capture,first,binary}]) -> [[<<"1">>],[<<"2">>],[<<"3">>]]
    {
        let outer = match_caps(
            run(
                &t,
                bin("a1b2c3"),
                bin(r"\d"),
                list(vec![atom("global"), capture(atom("first"), "binary")]),
            ),
            "global_first_binary",
        );
        let got: Vec<Vec<Vec<u8>>> = proper_list(&outer)
            .iter()
            .map(|inner| proper_list(inner).iter().map(decode_bin).collect())
            .collect();
        assert_eq!(
            got,
            vec![
                vec![b"1".to_vec()],
                vec![b"2".to_vec()],
                vec![b"3".to_vec()]
            ],
            "global_first_binary"
        );
    }
    // re:run("a1b2","(\\w)(\\d)",[global,{capture,all,index}])
    //   -> [[{0,2},{0,1},{1,1}],[{2,2},{2,1},{3,1}]]
    assert_global_spans(
        run(
            &t,
            bin("a1b2"),
            bin(r"(\w)(\d)"),
            list(vec![atom("global"), capture(atom("all"), "index")]),
        ),
        "global_all_index",
        &[vec![(0, 2), (0, 1), (1, 1)], vec![(2, 2), (2, 1), (3, 1)]],
    );
    // {offset, 3}: search starts 3 bytes in; offsets stay ABSOLUTE.
    // re:run("abcabc","bc",[{offset,3},{capture,first,index}]) -> {match,[{4,2}]}
    assert_spans(
        run(
            &t,
            bin("abcabc"),
            bin("bc"),
            list(vec![
                tup(vec![atom("offset"), int(3)]),
                capture(atom("first"), "index"),
            ]),
        ),
        "offset_first",
        &[(4, 2)],
    );
    // offset exactly == subject length is VALID (empty-tail search):
    // re:run("abc","",[{offset,3},{capture,first,index}]) -> {match,[{3,0}]}
    assert_spans(
        run(
            &t,
            bin("abc"),
            bin(""),
            list(vec![
                tup(vec![atom("offset"), int(3)]),
                capture(atom("first"), "index"),
            ]),
        ),
        "offset_at_end",
        &[(3, 0)],
    );
    // global + offset: re:run("a1a2a3","a(\\d)",[global,{offset,2},{capture,all,index}])
    //   -> [[{2,2},{3,1}],[{4,2},{5,1}]]
    assert_global_spans(
        run(
            &t,
            bin("a1a2a3"),
            bin(r"a(\d)"),
            list(vec![
                atom("global"),
                tup(vec![atom("offset"), int(2)]),
                capture(atom("all"), "index"),
            ]),
        ),
        "global_offset",
        &[vec![(2, 2), (3, 1)], vec![(4, 2), (5, 1)]],
    );
}

/// FIXED divergence #1: a bad `{offset, N}` raises `badarg`, not `nomatch`.
/// OTP 29.0.5 probes:
///   re:run("abc","b",[{offset,10}])  -> error:badarg   (past the end)
///   re:run("abc","b",[{offset,-1}])  -> error:badarg   (negative)
///   re:run("abc","b",[{offset,foo}]) -> error:badarg   (non-integer)
/// DREAM had returned `nomatch` (past-end) / a spurious match (negative).
#[test]
fn run_offset_out_of_range_is_badarg() {
    let t = BifTable::new();
    assert_badarg(
        run(
            &t,
            bin("abc"),
            bin("b"),
            list(vec![tup(vec![atom("offset"), int(10)])]),
        ),
        "offset_past_end_badarg",
    );
    assert_badarg(
        run(
            &t,
            bin("abc"),
            bin("b"),
            list(vec![tup(vec![atom("offset"), int(-1)])]),
        ),
        "offset_negative_badarg",
    );
    assert_badarg(
        run(
            &t,
            bin("abc"),
            bin("b"),
            list(vec![tup(vec![atom("offset"), atom("foo")])]),
        ),
        "offset_non_integer_badarg",
    );
}

// ===========================================================================
// re:run/3 -- compile-time flags exercised at run time
// ===========================================================================

#[test]
fn run_flag_matrix() {
    let t = BifTable::new();
    // caseless: re:run("ABC","abc",[caseless,{capture,first,binary}]) -> [<<"ABC">>]
    assert_binaries(
        run(
            &t,
            bin("ABC"),
            bin("abc"),
            list(vec![atom("caseless"), capture(atom("first"), "binary")]),
        ),
        "caseless",
        &[b"ABC"],
    );
    // multiline: re:run("a\nb","^b",[multiline,{capture,first,index}]) -> {match,[{2,1}]}
    assert_spans(
        run(
            &t,
            bin("a\nb"),
            bin("^b"),
            list(vec![atom("multiline"), capture(atom("first"), "index")]),
        ),
        "multiline",
        &[(2, 1)],
    );
    // dotall: re:run("a\nb",".",[dotall,{capture,first,binary}]) -> [<<"a">>]
    assert_binaries(
        run(
            &t,
            bin("a\nb"),
            bin("."),
            list(vec![atom("dotall"), capture(atom("first"), "binary")]),
        ),
        "dotall",
        &[b"a"],
    );
    // extended: re:run("a b c","a b c",[extended,...]) -> nomatch (whitespace is ignored in pattern)
    assert_nomatch(
        run(
            &t,
            bin("a b c"),
            bin("a b c"),
            list(vec![atom("extended"), capture(atom("first"), "binary")]),
        ),
        "extended",
    );
    // anchored: re:run("xabc","abc",[anchored]) -> nomatch; re:run("abc","abc",[anchored]) -> {match,[{0,3}]}
    assert_nomatch(
        run(&t, bin("xabc"), bin("abc"), list(vec![atom("anchored")])),
        "anchored_miss",
    );
    assert_spans(
        run(
            &t,
            bin("abc"),
            bin("abc"),
            list(vec![atom("anchored"), capture(atom("first"), "index")]),
        ),
        "anchored_hit",
        &[(0, 3)],
    );
    // no_auto_capture: unnamed groups demoted; re:run("abc","(a)(b)c",[no_auto_capture,{capture,all,index}]) -> {match,[{0,3}]}
    assert_spans(
        run(
            &t,
            bin("abc"),
            bin("(a)(b)c"),
            list(vec![atom("no_auto_capture"), capture(atom("all"), "index")]),
        ),
        "no_auto_capture",
        &[(0, 3)],
    );
    // notempty: empty whole-match at the start is rejected; scan continues.
    // re:run("baa","a*",[notempty,{capture,first,index}]) -> {match,[{1,2}]}
    assert_spans(
        run(
            &t,
            bin("baa"),
            bin("a*"),
            list(vec![atom("notempty"), capture(atom("first"), "index")]),
        ),
        "notempty",
        &[(1, 2)],
    );
    // notempty + global skips the empty separators:
    // re:run("a,b,","[^,]*",[notempty,global,{capture,first,binary}]) -> [[<<"a">>],[<<"b">>]]
    {
        let outer = match_caps(
            run(
                &t,
                bin("a,b,"),
                bin("[^,]*"),
                list(vec![
                    atom("notempty"),
                    atom("global"),
                    capture(atom("first"), "binary"),
                ]),
            ),
            "notempty_global",
        );
        let got: Vec<Vec<Vec<u8>>> = proper_list(&outer)
            .iter()
            .map(|inner| proper_list(inner).iter().map(decode_bin).collect())
            .collect();
        assert_eq!(
            got,
            vec![vec![b"a".to_vec()], vec![b"b".to_vec()]],
            "notempty_global"
        );
    }
}

/// FIXED divergence #2: `firstline` -- the match must START before the first
/// newline (the span may continue past it). OTP 29.0.5 probes:
///   re:run("abc\nxyz","abc",[firstline]) -> {match,[{0,3}]}  (line 1)
///   re:run("xyz\nabc","abc",[firstline]) -> nomatch          (starts on line 2)
///   re:run("xyabcz\nq","abc",[firstline]) -> {match,[{2,3}]} (mid line 1)
///   re:run("xy\nz","y.z",[firstline,dotall]) -> {match,[{1,3}]} (spans newline)
///   re:run("x\nabc","abc",[firstline,multiline]) -> nomatch  (ml does not override)
/// DREAM's old `(?m)\A` prefix both over-anchored (missed mid-line starts) and
/// under-anchored (matched on later lines when multiline was also set).
#[test]
fn run_firstline_semantics() {
    let t = BifTable::new();
    let fl = |s: &str, p: &str, extra: Vec<Term>| {
        let mut o = vec![atom("firstline")];
        o.extend(extra);
        o.push(capture(atom("first"), "index"));
        run(&t, bin(s), bin(p), list(o))
    };
    assert_spans(fl("abc\nxyz", "abc", vec![]), "firstline_line1", &[(0, 3)]);
    assert_nomatch(fl("xyz\nabc", "abc", vec![]), "firstline_line2");
    assert_spans(
        fl("xyabcz\nq", "abc", vec![]),
        "firstline_midline1",
        &[(2, 3)],
    );
    assert_spans(
        fl("xy\nz", "y.z", vec![atom("dotall")]),
        "firstline_spans_nl",
        &[(1, 3)],
    );
    assert_nomatch(
        fl("x\nabc", "abc", vec![atom("multiline")]),
        "firstline_ml_no_override",
    );
    // firstline preserves capture-group numbering (the lookbehind is zero-width):
    // re:run("xyabcz","(abc)",[firstline,{capture,first,index}]) -> {match,[{2,3}]}
    assert_spans(
        run(
            &t,
            bin("xyabcz"),
            bin("(abc)"),
            list(vec![atom("firstline"), capture(atom("first"), "index")]),
        ),
        "firstline_group_numbering",
        &[(2, 3)],
    );
}

// ===========================================================================
// re:run/3 -- unicode / ucp
// ===========================================================================

#[test]
fn run_unicode_and_ucp() {
    let t = BifTable::new();
    // Default (no ucp): \w is ASCII-only even under unicode.
    // re:run("café x","\\w+",[unicode,{capture,first,binary}]) -> {match,[<<"caf">>]}
    assert_binaries(
        run(
            &t,
            bin("café x"),
            bin(r"\w+"),
            list(vec![atom("unicode"), capture(atom("first"), "binary")]),
        ),
        "unicode_word_ascii_only",
        &[b"caf"],
    );
    // ucp widens \w to Unicode: re:run("café x","\\w+",[unicode,ucp,...]) -> {match,[<<"café"/utf8>>]}
    assert_binaries(
        run(
            &t,
            bin("café x"),
            bin(r"\w+"),
            list(vec![
                atom("unicode"),
                atom("ucp"),
                capture(atom("first"), "binary"),
            ]),
        ),
        "ucp_word_unicode",
        &["café".as_bytes()],
    );
    // Default (no ucp) \d is ASCII-only even under unicode:
    // re:run("１２ 9","\\d+",[unicode,{capture,first,binary}]) -> {match,[<<"9">>]}
    //   (the full-width "１２" are not ASCII digits; only the trailing ASCII "9" matches)
    assert_binaries(
        run(
            &t,
            bin("１２ 9"),
            bin(r"\d+"),
            list(vec![atom("unicode"), capture(atom("first"), "binary")]),
        ),
        "unicode_digit_ascii_only",
        &[b"9"],
    );
    // unicode offsets are BYTE offsets into the UTF-8 subject:
    // re:run("caféb","b",[unicode,{capture,first,index}]) -> {match,[{7,1}]}  (é is 2 bytes; "café" = 5 bytes)
    // Wait: "café" = c a f é = 5 bytes, then 'b' at byte 5. But OTP probe gave {7,1}
    // because the probe subject was the double-byte-encoded "café" -- using the proper
    // UTF-8 literal "caféb" here, 'b' sits at byte offset 5.
    assert_spans(
        run(
            &t,
            bin("caféb"),
            bin("b"),
            list(vec![atom("unicode"), capture(atom("first"), "index")]),
        ),
        "unicode_offset_bytes",
        &[(5, 1)],
    );
}

/// FIXED divergence #3: `unicode` with an invalid-UTF-8 subject/pattern.
/// OTP 29.0.5 probes:
///   re:run(<<255,97>>,"a",[unicode])              -> error:badarg
///   re:run(<<"ab">>,<<255,97>>,[unicode])         -> error:badarg
///   re:replace(<<255,97>>,"a","X",[unicode,...])  -> error:badarg
///   re:split(<<255,97>>,"a",[unicode,...])        -> error:badarg
///   re:compile(<<255,97>>,[unicode])              -> {error, {Reason, 0}}
///   re:compile(<<255,97>>,[])                     -> {ok, MP}  (latin1, no error)
/// DREAM had latin1-decoded and matched (silent wrong answer).
#[test]
fn unicode_invalid_utf8_is_rejected() {
    let t = BifTable::new();
    assert_badarg(
        run(&t, binb(&[255, 97]), bin("a"), list(vec![atom("unicode")])),
        "unicode_bad_utf8_subject",
    );
    assert_badarg(
        run(&t, bin("ab"), binb(&[255, 97]), list(vec![atom("unicode")])),
        "unicode_bad_utf8_pattern",
    );
    assert_badarg(
        replace(
            &t,
            binb(&[255, 97]),
            bin("a"),
            bin("X"),
            list(vec![atom("unicode"), ret("binary")]),
        ),
        "unicode_bad_utf8_replace",
    );
    assert_badarg(
        split(
            &t,
            binb(&[255, 97]),
            bin("a"),
            list(vec![atom("unicode"), ret("binary")]),
        ),
        "unicode_bad_utf8_split",
    );
    // compile: invalid-UTF-8 under unicode is a SHAPED {error, {Charlist, 0}} tuple, NOT a raise.
    let r = compile(&t, binb(&[255, 97]), list(vec![atom("unicode")]));
    match r.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "error") => match es[1].view() {
            ReprView::Tuple(inner) if inner.len() == 2 => {
                assert!(
                    !proper_list(&inner[0]).is_empty(),
                    "compile error message must be a non-empty charlist"
                );
                assert!(
                    matches!(inner[1].view(), ReprView::Int(0)),
                    "compile error position must be 0"
                );
            }
            _ => panic!(
                "compile unicode bad utf8: expected {{Charlist, Pos}}, got {:?}",
                es[1]
            ),
        },
        _ => panic!("compile unicode bad utf8: expected {{error, _}}, got {r:?}"),
    }
    // Without unicode the same bytes compile fine (latin1):
    let r2 = compile(&t, binb(&[255, 97]), list(vec![]));
    assert!(
        matches!(r2.view(), ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "ok")),
        "compile latin1 high bytes: expected {{ok, MP}}, got {r2:?}"
    );
}

// ===========================================================================
// re:run/3 -- PCRE constructs (lookaround / backrefs)
// ===========================================================================

#[test]
fn run_pcre_constructs() {
    let t = BifTable::new();
    // Backref in pattern: re:run("hello hello","(\\w+) \\1",[{capture,first,binary}]) -> [<<"hello hello">>]
    assert_binaries(
        run(
            &t,
            bin("hello hello"),
            bin(r"(\w+) \1"),
            list(vec![capture(atom("first"), "binary")]),
        ),
        "backref_pattern",
        &[b"hello hello"],
    );
    // Named backref: re:run("abcabc","(?<x>abc)\\k<x>",[{capture,first,binary}]) -> [<<"abcabc">>]
    assert_binaries(
        run(
            &t,
            bin("abcabc"),
            bin(r"(?<x>abc)\k<x>"),
            list(vec![capture(atom("first"), "binary")]),
        ),
        "named_backref_pattern",
        &[b"abcabc"],
    );
    // Lookbehind global: re:run("a1b2","(?<=\\d)\\w",[global,{capture,first,binary}]) -> [[<<"b">>]]
    {
        let outer = match_caps(
            run(
                &t,
                bin("a1b2"),
                bin(r"(?<=\d)\w"),
                list(vec![atom("global"), capture(atom("first"), "binary")]),
            ),
            "lookbehind_global",
        );
        let got: Vec<Vec<Vec<u8>>> = proper_list(&outer)
            .iter()
            .map(|inner| proper_list(inner).iter().map(decode_bin).collect())
            .collect();
        assert_eq!(got, vec![vec![b"b".to_vec()]], "lookbehind_global");
    }
}

// ===========================================================================
// re:split/3
// ===========================================================================

#[test]
fn split_battery() {
    let t = BifTable::new();
    // re:split("a,b,c",",",[{return,binary}]) -> [<<"a">>,<<"b">>,<<"c">>]
    assert_split(
        t_split(&t, "a,b,c", ",", vec![ret("binary")]),
        "split_basic",
        &[b"a", b"b", b"c"],
    );
    // trim drops trailing empties: re:split("a,b,,",",",[{return,binary},trim]) -> [<<"a">>,<<"b">>]
    assert_split(
        t_split(&t, "a,b,,", ",", vec![ret("binary"), atom("trim")]),
        "split_trim",
        &[b"a", b"b"],
    );
    // without trim the empties stay: re:split("a,b,,",",",[{return,binary}]) -> [<<"a">>,<<"b">>,<<>>,<<>>]
    assert_split(
        t_split(&t, "a,b,,", ",", vec![ret("binary")]),
        "split_no_trim",
        &[b"a", b"b", b"", b""],
    );
    // {parts,2}: at most 2 parts; remainder is the 2nd. re:split("a,b,c,d",",",[{return,binary},{parts,2}]) -> [<<"a">>,<<"b,c,d">>]
    assert_split(
        t_split(
            &t,
            "a,b,c,d",
            ",",
            vec![ret("binary"), tup(vec![atom("parts"), int(2)])],
        ),
        "split_parts2",
        &[b"a", b"b,c,d"],
    );
    // {parts,1}: whole subject. re:split("a,b,c",",",[{return,binary},{parts,1}]) -> [<<"a,b,c">>]
    assert_split(
        t_split(
            &t,
            "a,b,c",
            ",",
            vec![ret("binary"), tup(vec![atom("parts"), int(1)])],
        ),
        "split_parts1",
        &[b"a,b,c"],
    );
    // Capturing group is interleaved: re:split("a1b2c","(\\d)",[{return,binary}]) -> [<<"a">>,<<"1">>,<<"b">>,<<"2">>,<<"c">>]
    assert_split(
        t_split(&t, "a1b2c", r"(\d)", vec![ret("binary")]),
        "split_group",
        &[b"a", b"1", b"b", b"2", b"c"],
    );
    // Multi-group split: re:split("a1-b2","(\\w)(\\d)",[{return,binary}]) -> [<<>>,<<"a">>,<<"1">>,<<"-">>,<<"b">>,<<"2">>,<<>>]
    assert_split(
        t_split(&t, "a1-b2", r"(\w)(\d)", vec![ret("binary")]),
        "split_multi_group",
        &[b"", b"a", b"1", b"-", b"b", b"2", b""],
    );
    // return list: re:split("a,b",",",[{return,list}]) -> ["a","b"]
    {
        let o = split(&t, bin("a,b"), bin(","), list(vec![ret("list")]));
        let term = term_of(o, "split_list");
        let got: Vec<String> = proper_list(&term).iter().map(decode_charlist).collect();
        assert_eq!(got, vec!["a", "b"], "split_list");
    }
    // empty pattern: re:split("abc","",[{return,binary}]) -> [<<"a">>,<<"b">>,<<"c">>,<<>>]
    assert_split(
        t_split(&t, "abc", "", vec![ret("binary")]),
        "split_empty_pat",
        &[b"a", b"b", b"c", b""],
    );
    // zero-width lookbehind: re:split("a1b2c3","(?<=\\d)",[{return,binary}]) -> [<<"a1">>,<<"b2">>,<<"c3">>,<<>>]
    assert_split(
        t_split(&t, "a1b2c3", r"(?<=\d)", vec![ret("binary")]),
        "split_lookbehind",
        &[b"a1", b"b2", b"c3", b""],
    );
}

/// Helper: run `re:split/3` and return the Outcome for `assert_split` to take
/// by reference (keeps the call sites in `split_battery` terse).
fn t_split(t: &BifTable, s: &str, p: &str, opts: Vec<Term>) -> Outcome {
    split(t, bin(s), bin(p), list(opts))
}

// ===========================================================================
// re:replace/{3,4}
// ===========================================================================

#[test]
fn replace_battery() {
    let t = BifTable::new();
    // & is the whole match: re:replace("abc","b","[&]",[{return,binary}]) -> <<"a[b]c">>
    assert_replace_bytes(
        replace(
            &t,
            bin("abc"),
            bin("b"),
            bin("[&]"),
            list(vec![ret("binary")]),
        ),
        "replace_amp",
        b"a[b]c",
    );
    // \N numbered refs: re:replace("2024-01","(\\d+)-(\\d+)","\\2/\\1",[{return,binary}]) -> <<"01/2024">>
    assert_replace_bytes(
        replace(
            &t,
            bin("2024-01"),
            bin(r"(\d+)-(\d+)"),
            bin(r"\2/\1"),
            list(vec![ret("binary")]),
        ),
        "replace_numbered_refs",
        b"01/2024",
    );
    // \g{N} braced numeric refs: re:replace("ab","(a)(b)","\\g{2}\\g{1}",[{return,binary}]) -> <<"ba">>
    assert_replace_bytes(
        replace(
            &t,
            bin("ab"),
            bin("(a)(b)"),
            bin(r"\g{2}\g{1}"),
            list(vec![ret("binary")]),
        ),
        "replace_braced_numeric",
        b"ba",
    );
    // global: re:replace("aaa","a","X",[global,{return,binary}]) -> <<"XXX">>
    assert_replace_bytes(
        replace(
            &t,
            bin("aaa"),
            bin("a"),
            bin("X"),
            list(vec![atom("global"), ret("binary")]),
        ),
        "replace_global",
        b"XXX",
    );
    // & and \1 together: re:replace("ab","(a)(b)","&-\\1-\\2",[{return,binary}]) -> <<"ab-a-b">>
    assert_replace_bytes(
        replace(
            &t,
            bin("ab"),
            bin("(a)(b)"),
            bin(r"&-\1-\2"),
            list(vec![ret("binary")]),
        ),
        "replace_amp_and_groups",
        b"ab-a-b",
    );
    // \& is a LITERAL ampersand: re:replace("ab","a","\\&",[{return,binary}]) -> <<"&b">>
    assert_replace_bytes(
        replace(
            &t,
            bin("ab"),
            bin("a"),
            bin(r"\&"),
            list(vec![ret("binary")]),
        ),
        "replace_literal_amp",
        b"&b",
    );
    // \\ is a LITERAL backslash: re:replace("ab","a","\\\\",[{return,binary}]) -> <<"\\b">>
    assert_replace_bytes(
        replace(
            &t,
            bin("ab"),
            bin("a"),
            bin(r"\\"),
            list(vec![ret("binary")]),
        ),
        "replace_literal_backslash",
        b"\\b",
    );
    // no match returns the subject unchanged: re:replace("abc","z","X",[{return,binary}]) -> <<"abc">>
    assert_replace_bytes(
        replace(
            &t,
            bin("abc"),
            bin("z"),
            bin("X"),
            list(vec![ret("binary")]),
        ),
        "replace_no_match",
        b"abc",
    );
    // default `iodata` return is OTP's UNFLATTENED cons structure:
    // re:replace("abc","b","X",[]) -> [<<"a">>,<<"X">>|<<"c">>]  (flattens to "aXc")
    {
        let o = replace(&t, bin("abc"), bin("b"), bin("X"), list(vec![]));
        let term = term_of(o, "replace_iodata_shape");
        // Raw shape: improper list [<<"a">>,<<"X">>|<<"c">>].
        let head = proper_list_with_tail(&term);
        assert_eq!(
            head.0.len(),
            2,
            "iodata: expected two list cells before the improper tail"
        );
        assert_eq!(decode_bin(&head.0[0]), b"a");
        assert_eq!(decode_bin(&head.0[1]), b"X");
        assert_eq!(decode_bin(&head.1.expect("improper tail")), b"c");
        assert_eq!(flatten_iodata(&term), b"aXc", "iodata flattens to aXc");
    }
    // global with refs: re:replace("a1b2","(\\d)","<\\1>",[global,{return,binary}]) -> <<"a<1>b<2>">>
    assert_replace_bytes(
        replace(
            &t,
            bin("a1b2"),
            bin(r"(\d)"),
            bin(r"<\1>"),
            list(vec![atom("global"), ret("binary")]),
        ),
        "replace_global_refs",
        b"a<1>b<2>",
    );
    // return list: re:replace("abc","b","X",[{return,list}]) -> "aXc"
    {
        let o = replace(&t, bin("abc"), bin("b"), bin("X"), list(vec![ret("list")]));
        let term = term_of(o, "replace_list");
        assert_eq!(decode_charlist(&term), "aXc", "replace_list");
    }
}

/// Decode a possibly-improper list into (proper-prefix elements, improper tail).
fn proper_list_with_tail(t: &Term) -> (Vec<Term>, Option<Term>) {
    let mut elems = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return (elems, None),
            ReprOwned::Cons(h, tl) => {
                elems.push(h);
                cur = tl;
            }
            other => return (elems, Some(Term::from_repr_owned(other))),
        }
    }
}

// ===========================================================================
// re:compile/2 error contracts
// ===========================================================================

#[test]
fn compile_error_shapes() {
    let t = BifTable::new();
    // Bad patterns -> {error, {MessageCharlist, Pos}}. OTP 29.0.5:
    //   re:compile("[")     -> {error,{"missing terminating ] for character class",1}}
    //   re:compile("(abc")  -> {error,{"missing closing parenthesis",4}}
    // DREAM cannot reproduce PCRE2 wording (different engine) but pins the SHAPE.
    for (label, pat) in [
        ("compile_unclosed_class", "["),
        ("compile_unbalanced_paren", "(abc"),
    ] {
        let r = compile(&t, bin(pat), list(vec![]));
        match r.view() {
            ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "error") => {
                match es[1].view() {
                    ReprView::Tuple(inner) if inner.len() == 2 => {
                        assert!(
                            !proper_list(&inner[0]).is_empty(),
                            "{label}: message charlist must be non-empty"
                        );
                        assert!(
                            matches!(inner[1].view(), ReprView::Int(_)),
                            "{label}: position must be an integer"
                        );
                    }
                    _ => panic!("{label}: expected {{Charlist, Pos}}, got {:?}", es[1]),
                }
            }
            _ => panic!("{label}: expected {{error, _}}, got {r:?}"),
        }
    }
    // Unknown compile option -> error:badarg (NOT a `{error, badopt}` tuple).
    // OTP's `re:compile/2` is a NIF whose C BIF rejects unknown options by
    // raising (probed OTP 29.0.5: `re:compile(<<"a">>,[bogus])` ->
    // `error:badarg`; `re.erl` throws `badopt` -> `badarg_with_cause`). The
    // `{error, _}` shape is reserved for a real PATTERN error, never an option
    // error. (Was `{error, badopt}` before the differential-sweep fix.)
    assert_badarg(
        compile_outcome(bin("a"), list(vec![atom("totally_bogus_option")])),
        "compile_unknown_option_is_badarg",
    );
    // A bad *tuple* option likewise raises (probed OTP 29.0.5:
    // `re:compile(<<"a">>,[{bogus,1}])` -> `error:badarg`).
    assert_badarg(
        compile_outcome(bin("a"), list(vec![tup(vec![atom("bogus"), int(1)])])),
        "compile_unknown_tuple_option_is_badarg",
    );
}

// ===========================================================================
// re:inspect/2
// ===========================================================================

#[test]
fn inspect_namelist_is_sorted() {
    let t = BifTable::new();
    // re:inspect(MP, namelist) reports names SORTED. OTP 29.0.5:
    // {ok,MP}=re:compile("(?<foo>a)(?<bar>b)"), re:inspect(MP,namelist) -> {namelist,[<<"bar">>,<<"foo">>]}
    let mp = compile(&t, bin("(?<foo>a)(?<bar>b)"), list(vec![]));
    let mp = match mp.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "ok") => es[1].clone(),
        _ => panic!("expected {{ok, MP}}, got {mp:?}"),
    };
    let o = call(&t, "re", "inspect", 2, &[mp, atom("namelist")]);
    let term = term_of(o, "inspect_namelist");
    match term.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "namelist") => {
            let names: Vec<Vec<u8>> = proper_list(&es[1]).iter().map(decode_bin).collect();
            assert_eq!(
                names,
                vec![b"bar".to_vec(), b"foo".to_vec()],
                "namelist must be sorted"
            );
        }
        _ => panic!("expected {{namelist, _}}, got {term:?}"),
    }
}

// ===========================================================================
// Run options against a PRE-COMPILED pattern
// ===========================================================================

/// `{ok, MP}` -> `MP`.
fn mp(t: &BifTable, pattern: &str, opts: Vec<Term>) -> Term {
    let compiled = compile(t, bin(pattern), list(opts));
    match compiled.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "ok") => es[1].clone(),
        _ => panic!("expected {{ok, MP}} for {pattern:?}, got {compiled:?}"),
    }
}

/// Run-time options were parsed, accepted, and then DROPPED whenever the
/// pattern was already compiled, so pre-compiling a pattern -- the documented
/// way to make repeated matching cheap -- changed the ANSWER rather than only
/// the cost. Every value below was probed against OTP 29.0.5 with the same
/// two-step `{ok, MP} = re:compile(...)`, `re:run(Subject, MP, Options)`.
#[test]
fn run_options_apply_to_a_precompiled_pattern() {
    let t = BifTable::new();

    // re:run("ABCabcdABC", MP("abc"), [anchored]) -> nomatch  (the inline form
    // already answered nomatch, so the two forms disagreed with each other).
    let abc = mp(&t, "abc", vec![]);
    assert_nomatch(
        run(
            &t,
            bin("ABCabcdABC"),
            abc.clone(),
            list(vec![atom("anchored")]),
        ),
        "anchored_mp_miss",
    );
    // re:run("abcdABC", MP("abc"), [anchored]) -> {match,[{0,3}]}
    assert_spans(
        run(&t, bin("abcdABC"), abc, list(vec![atom("anchored")])),
        "anchored_mp_hit",
        &[(0, 3)],
    );

    // re:run("", MP("a?b?"), [notempty]) -> nomatch (plain -> {match,[{0,0}]})
    let opt = mp(&t, "a?b?", vec![]);
    assert_spans(
        run(&t, bin(""), opt.clone(), list(vec![])),
        "notempty_mp_absent",
        &[(0, 0)],
    );
    assert_nomatch(
        run(&t, bin(""), opt, list(vec![atom("notempty")])),
        "notempty_mp",
    );

    // notbol: re:run("abc", MP("^a"), [notbol]) -> nomatch (plain {match,[{0,1}]})
    let bol = mp(&t, "^a", vec![]);
    assert_spans(
        run(&t, bin("abc"), bol.clone(), list(vec![])),
        "notbol_absent",
        &[(0, 1)],
    );
    assert_nomatch(
        run(&t, bin("abc"), bol, list(vec![atom("notbol")])),
        "notbol",
    );
    // Under multiline `^` still anchors after an interior newline, so notbol
    // suppresses only the subject's own start:
    //   re:run("ab\nc", MP("^a",[multiline]), [notbol]) -> nomatch
    //   re:run("ab\nc", MP("^c",[multiline]), [notbol]) -> {match,[{3,1}]}
    assert_nomatch(
        run(
            &t,
            bin("ab\nc"),
            mp(&t, "^a", vec![atom("multiline")]),
            list(vec![atom("notbol")]),
        ),
        "notbol_multiline_start",
    );
    assert_spans(
        run(
            &t,
            bin("ab\nc"),
            mp(&t, "^c", vec![atom("multiline")]),
            list(vec![atom("notbol")]),
        ),
        "notbol_multiline_interior",
        &[(3, 1)],
    );

    // noteol: without multiline `$` never matches; with it, `$` still matches
    // before an interior newline but not at the subject's end.
    //   re:run("abc", MP("c$"), [noteol])            -> nomatch
    //   re:run("ab\nc", MP("b$",[multiline]),[noteol]) -> {match,[{1,1}]}
    //   re:run("ab\nc", MP("c$",[multiline]),[noteol]) -> nomatch
    let eol = mp(&t, "c$", vec![]);
    assert_spans(
        run(&t, bin("abc"), eol.clone(), list(vec![])),
        "noteol_absent",
        &[(2, 1)],
    );
    assert_nomatch(
        run(&t, bin("abc"), eol, list(vec![atom("noteol")])),
        "noteol",
    );
    assert_spans(
        run(
            &t,
            bin("ab\nc"),
            mp(&t, "b$", vec![atom("multiline")]),
            list(vec![atom("noteol")]),
        ),
        "noteol_multiline_interior",
        &[(1, 1)],
    );
    assert_nomatch(
        run(
            &t,
            bin("ab\nc"),
            mp(&t, "c$", vec![atom("multiline")]),
            list(vec![atom("noteol")]),
        ),
        "noteol_multiline_end",
    );

    // The inline form honours the same two options.
    // re:run("abc", "^a", [notbol]) -> nomatch; re:run("abc","c$",[noteol]) -> nomatch
    assert_nomatch(
        run(&t, bin("abc"), bin("^a"), list(vec![atom("notbol")])),
        "notbol_inline",
    );
    assert_nomatch(
        run(&t, bin("abc"), bin("c$"), list(vec![atom("noteol")])),
        "noteol_inline",
    );
}

/// PCRE2 fixes most options at COMPILE time, so OTP refuses them rather than
/// ignoring them when `re:run/3` is handed an already-compiled pattern
/// (`erl_bif_re.c`: `PARSE_FLAG_UNIQUE_COMPILE_OPT` -> `BIF_ERROR(BADARG)`,
/// and a `{newline, _}` / `bsr_*` that contradicts the compiled setting).
/// DREAM accepted all of them silently. Probed against OTP 29.0.5.
#[test]
fn compile_only_run_options_are_refused_on_a_precompiled_pattern() {
    let t = BifTable::new();
    let abc = mp(&t, "abc", vec![]);
    for opt in [
        "caseless",
        "multiline",
        "dotall",
        "extended",
        "ungreedy",
        "ucp",
        "unicode",
        "dupnames",
        "firstline",
        "dollar_endonly",
        "no_auto_capture",
        "no_start_optimize",
        "never_utf",
    ] {
        assert_badarg(run(&t, bin("ABC"), abc.clone(), list(vec![atom(opt)])), opt);
    }

    // A changed newline or BSR convention is badarg; an UNCHANGED one is
    // accepted. re:run("abcdABCabcd\r\n", MP("abcd$"), [{newline,lf}]) -> nomatch
    // (accepted, and correctly does not match before the CRLF).
    let dollar = mp(&t, "abcd$", vec![]);
    assert_nomatch(
        run(
            &t,
            bin("abcdABCabcd\r\n"),
            dollar.clone(),
            list(vec![tup(vec![atom("newline"), atom("lf")])]),
        ),
        "newline_unchanged_is_accepted",
    );
    assert_badarg(
        run(
            &t,
            bin("abcdABCabcd\r\n"),
            dollar.clone(),
            list(vec![tup(vec![atom("newline"), atom("crlf")])]),
        ),
        "newline_changed_is_badarg",
    );
    assert_badarg(
        run(
            &t,
            bin("abcdABCabcd\r\n"),
            dollar,
            list(vec![atom("bsr_anycrlf")]),
        ),
        "bsr_changed_is_badarg",
    );

    // `export` is rejected for `re:run/3` outright, whatever the pattern is:
    // re:run("abc","abc",[export]) -> badarg (re:compile/2 accepts it).
    assert_badarg(
        run(&t, bin("abc"), bin("abc"), list(vec![atom("export")])),
        "export_is_not_a_run_option",
    );
}

/// `build_capture`'s list arm takes an integer as a group INDEX and an atom,
/// bitstring, or (io)list as a group NAME, and raises `badarg` on anything
/// else or on an improper tail. DREAM used to SKIP what it did not recognise,
/// so `{capture, [1, {a}]}` answered a phantom `{-1, 0}` where OTP raises, and
/// a `"Name"` charlist was dropped entirely. Probed against OTP 29.0.5.
#[test]
fn capture_list_elements_are_validated() {
    let t = BifTable::new();
    // re:run("apa","p",[{capture,[1,{a}]},global]) -> badarg
    assert_badarg(
        run(
            &t,
            bin("apa"),
            bin("p"),
            list(vec![
                tup(vec![
                    atom("capture"),
                    list(vec![int(1), tup(vec![atom("a")])]),
                ]),
                atom("global"),
            ]),
        ),
        "capture_list_bad_element",
    );
    // A charlist names a group exactly as an atom does:
    // re:run("ABCabcdABC", MP(".*(?<FOO>abcd).*"), [{capture,["FOO"],list}])
    //   -> {match,["abcd"]}
    let named = mp(&t, ".*(?<FOO>abcd).*", vec![]);
    let charlist_foo = list(vec![
        int(i64::from(b'F')),
        int(i64::from(b'O')),
        int(i64::from(b'O')),
    ]);
    assert_lists(
        run(
            &t,
            bin("ABCabcdABC"),
            named.clone(),
            list(vec![capture(list(vec![charlist_foo]), "list")]),
        ),
        "capture_charlist_name",
        &["abcd"],
    );
    // An out-of-range index still reports the absent-group span.
    // re:run("ABCabcdABC", MP, [{capture,[200]}]) -> {match,[{-1,0}]}
    assert_spans(
        run(
            &t,
            bin("ABCabcdABC"),
            named,
            list(vec![tup(vec![atom("capture"), list(vec![int(200)])])]),
        ),
        "capture_index_out_of_range",
        &[(-1, 0)],
    );
}

/// Duplicate subpattern names are an ambiguity PCRE2 refuses unless `dupnames`
/// is set; DREAM compiled them and let a later by-name capture resolve to
/// whichever branch the engine preferred. OTP 29.0.5:
///   re:compile("(?<FOO>ABC)|(?<FOO>DEF)", [])          -> {error, {_, _}}
///   re:compile("(?<FOO>ABC)|(?<FOO>DEF)", [dupnames])  -> {ok, _}
///   re:run("", "(?<FOO>ABC)|(?<FOO>DEF)", [])          -> badarg
/// The message text is PCRE2's own diagnostic and is not reproduced verbatim;
/// the `{error, {Charlist, Position}}` SHAPE is (see `compile_error_shapes`).
#[test]
fn duplicate_group_names_need_dupnames() {
    let t = BifTable::new();
    let dup = "(?<FOO>ABC)|(?<FOO>DEF)";
    let refused = compile(&t, bin(dup), list(vec![]));
    match refused.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "error") => {}
        _ => panic!("expected {{error, _}} without dupnames, got {refused:?}"),
    }
    let accepted = compile(&t, bin(dup), list(vec![atom("dupnames")]));
    match accepted.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "ok") => {}
        _ => panic!("expected {{ok, _}} with dupnames, got {accepted:?}"),
    }
    assert_badarg(
        run(&t, bin(""), bin(dup), list(vec![])),
        "duplicate_names_inline_is_badarg",
    );
}

/// `report_errors` turns a pattern that does not compile into a VALUE rather
/// than a raise. OTP 29.0.5:
///   re:run("apa","(p",[])               -> badarg
///   re:run("apa","(p",[report_errors])  -> {error,{compile,{"missing closing parenthesis",2}}}
/// The message text is the engine's own compile diagnostic and is not
/// reproduced verbatim; the `{error, {compile, {Charlist, Position}}}` shape is.
#[test]
fn report_errors_returns_a_compile_error_term() {
    let t = BifTable::new();
    assert_badarg(
        run(&t, bin("apa"), bin("(p"), list(vec![])),
        "bad_pattern_without_report_errors",
    );
    let term = term_of(
        run(&t, bin("apa"), bin("(p"), list(vec![atom("report_errors")])),
        "bad_pattern_with_report_errors",
    );
    match term.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "error") => match es[1].view() {
            ReprView::Tuple(inner) if inner.len() == 2 && is_atom(&inner[0], "compile") => {
                match inner[1].view() {
                    ReprView::Tuple(pair) if pair.len() == 2 => {
                        assert!(
                            !decode_charlist(&pair[0]).is_empty(),
                            "compile error message must not be empty"
                        );
                        assert!(
                            matches!(pair[1].view(), ReprView::Int(_)),
                            "compile error position must be an integer, got {:?}",
                            pair[1]
                        );
                    }
                    _ => panic!("expected {{Message, Position}}, got {term:?}"),
                }
            }
            _ => panic!("expected {{compile, _}}, got {term:?}"),
        },
        _ => panic!("expected {{error, {{compile, _}}}}, got {term:?}"),
    }
}

// ===========================================================================
// Bounded known divergences (documented in re.rs) -- asserted at the
// DREAM-defined value with the OTP ground truth in the comment.
// ===========================================================================

/// `anchored` + `global` re-anchors at EACH continuation, as `re.erl`'s `grun`
/// loop does when it re-enters `internal_run/4` with the next `{offset, X}`
/// and PCRE2's match-time anchor still set:
///   re:run("aaa","a",[anchored,global,{capture,first,index}]) -> [[{0,1}],[{1,1}],[{2,1}]]
/// This was a bounded gap while `anchored` was compiled into the pattern as a
/// `\A` prefix (an absolute-start anchor cannot move with the continuation).
/// `anchored` is now a start-position test in the match loop, on both the
/// inline and the pre-compiled path, so the two agree.
#[test]
fn anchored_global_re_anchors_each_continuation() {
    let t = BifTable::new();
    assert_global_spans(
        run(
            &t,
            bin("aaa"),
            bin("a"),
            list(vec![
                atom("anchored"),
                atom("global"),
                capture(atom("first"), "index"),
            ]),
        ),
        "anchored_global_re_anchors",
        &[vec![(0, 1)], vec![(1, 1)], vec![(2, 1)]],
    );
}

/// BOUNDED DIVERGENCE: a NAMED `\g{name}` ref in a `re:replace` REPLACEMENT.
/// OTP's replacement grammar accepts only NUMERIC refs; a named `\g{name}`
/// crashes OTP with a `{badmatch,...}` inside `re:precomp_repl`
/// (`re:replace("xy","(?<a>x)","\\g{a}!",[...])` raises). DREAM does NOT crash
/// -- it passes the unrecognised template through literally. This is an
/// additive resilience divergence (a defined value over an internal crash).
#[test]
fn replace_named_ref_does_not_crash() {
    let t = BifTable::new();
    let o = replace(
        &t,
        bin("xy"),
        bin("(?<a>x)"),
        bin(r"\g{a}!"),
        list(vec![ret("binary")]),
    );
    // The exact passthrough bytes are DREAM-defined; the contract under test is
    // "produces a value, does not crash" (OTP crashes here).
    let term = term_of(o, "replace_named_ref");
    assert!(
        matches!(term.view(), ReprView::Binary(_)),
        "expected a binary result, got {term:?}"
    );
}

// ===========================================================================
// Differential-sweep regressions (round 2): empty-match GLOBAL semantics,
// `re:split` `group`, `extended` whitespace/comment handling, and the
// run/compile bad-input contracts. Each value was probed against OTP 29.0.5.
// ===========================================================================

/// `global` reports a zero-width match that sits directly after a non-empty
/// match -- the PCRE/OTP empty-match advance rule. DREAM's previous
/// `fancy_regex::captures_iter` path SUPPRESSED these (Rust's deliberate
/// "skip the empty match adjacent to a real one" rule), dropping every `{N,0}`
/// that followed a non-empty span. Probed OTP 29.0.5:
///   re:run("aaa","a*",[global,{capture,all,index}]) -> [[{0,3}],[{3,0}]]
///   re:run("abc","a*",[global,{capture,all,index}]) -> [[{0,1}],[{1,0}],[{2,0}],[{3,0}]]
///   re:run("a,b,","[^,]*",[global,...]) -> [[{0,1}],[{1,0}],[{2,1}],[{3,0}],[{4,0}]]
#[test]
fn run_global_empty_match_advance() {
    let t = BifTable::new();
    let cap = capture(atom("all"), "index");
    assert_global_spans(
        run(
            &t,
            bin("aaa"),
            bin("a*"),
            list(vec![atom("global"), cap.clone()]),
        ),
        "global_aaa_astar",
        &[vec![(0, 3)], vec![(3, 0)]],
    );
    assert_global_spans(
        run(
            &t,
            bin("abc"),
            bin("a*"),
            list(vec![atom("global"), cap.clone()]),
        ),
        "global_abc_astar",
        &[vec![(0, 1)], vec![(1, 0)], vec![(2, 0)], vec![(3, 0)]],
    );
    assert_global_spans(
        run(
            &t,
            bin("a,b,"),
            bin("[^,]*"),
            list(vec![atom("global"), cap.clone()]),
        ),
        "global_csv_emptyish",
        &[
            vec![(0, 1)],
            vec![(1, 0)],
            vec![(2, 1)],
            vec![(3, 0)],
            vec![(4, 0)],
        ],
    );
    // `notempty` still suppresses the zero-width whole-matches but keeps
    // advancing to the later non-empty ones (OTP `[notempty,global]`).
    assert_global_spans(
        run(
            &t,
            bin("a,b,"),
            bin("[^,]*"),
            list(vec![atom("notempty"), atom("global"), cap]),
        ),
        "global_csv_notempty",
        &[vec![(0, 1)], vec![(2, 1)]],
    );
}

/// `re:replace` with `global` inserts the replacement at a zero-width match
/// that follows a non-empty match, matching OTP's `[global]` empty-match rule
/// (the replace path had the same `captures_iter` suppression bug as run).
/// Probed OTP 29.0.5:
///   re:replace("xax","a*","-",[global,{return,binary}]) -> <<"-x--x-">>
///   re:replace("aaa","a*","-",[global,{return,binary}]) -> <<"--">>
#[test]
fn replace_global_empty_match_advance() {
    let t = BifTable::new();
    assert_replace_bytes(
        replace(
            &t,
            bin("xax"),
            bin("a*"),
            bin("-"),
            list(vec![atom("global"), ret("binary")]),
        ),
        "replace_xax_astar",
        b"-x--x-",
    );
    assert_replace_bytes(
        replace(
            &t,
            bin("aaa"),
            bin("a*"),
            bin("-"),
            list(vec![atom("global"), ret("binary")]),
        ),
        "replace_aaa_astar",
        b"--",
    );
}

/// `re:split` with `group` wraps each split element (the kept text + that
/// match's sub-captures) into a sublist; the trailing remainder is its own
/// singleton sublist. Probed OTP 29.0.5:
///   re:split("a1b2c","(\\d)",[{return,binary},group]) ->
///       [[<<"a">>,<<"1">>],[<<"b">>,<<"2">>],[<<"c">>]]
///   re:split("a1b2c","\\d",[{return,binary},group]) ->
///       [[<<"a">>],[<<"b">>],[<<"c">>]]
#[test]
fn split_group_option() {
    let t = BifTable::new();
    let to_nested = |o: Outcome, label: &str| -> Vec<Vec<Vec<u8>>> {
        let term = term_of(o, label);
        proper_list(&term)
            .iter()
            .map(|sub| proper_list(sub).iter().map(decode_bin).collect())
            .collect()
    };
    let got = to_nested(
        split(
            &t,
            bin("a1b2c"),
            bin(r"(\d)"),
            list(vec![ret("binary"), atom("group")]),
        ),
        "split_group_captures",
    );
    assert_eq!(
        got,
        vec![
            vec![b"a".to_vec(), b"1".to_vec()],
            vec![b"b".to_vec(), b"2".to_vec()],
            vec![b"c".to_vec()],
        ],
        "split group with captures"
    );
    let got = to_nested(
        split(
            &t,
            bin("a1b2c"),
            bin(r"\d"),
            list(vec![ret("binary"), atom("group")]),
        ),
        "split_group_no_captures",
    );
    assert_eq!(
        got,
        vec![
            vec![b"a".to_vec()],
            vec![b"b".to_vec()],
            vec![b"c".to_vec()],
        ],
        "split group without captures"
    );
}

/// `extended` (`/x`) whitespace + comment handling matches PCRE2 exactly:
/// escaped whitespace is literal, whitespace inside a class is literal, `#`
/// outside a class is a line comment, and `(?#...)` comment groups survive.
/// DREAM does the stripping itself (the `regex`-crate `ignore_whitespace`
/// flag drops escaped spaces and rejects class whitespace). Probed OTP 29.0.5:
///   re:run("a b","a\\ b",[extended])      -> {match,[<<"a b">>]}
///   re:run("a b","a[ ]b",[extended])      -> {match,[<<"a b">>]}
///   re:run("ab","a # c\nb",[extended])    -> {match,[<<"ab">>]}
///   re:run("a#b","a\\#b",[extended])      -> {match,[<<"a#b">>]}
///   re:run("ab","a(?# note )b",[extended])-> {match,[<<"ab">>]}
#[test]
fn run_extended_whitespace_and_comments() {
    let t = BifTable::new();
    let ext = || list(vec![atom("extended"), capture(atom("all"), "binary")]);
    assert_binaries(
        run(&t, bin("a b"), bin(r"a\ b"), ext()),
        "ext_escaped_space",
        &[b"a b"],
    );
    assert_binaries(
        run(&t, bin("a b"), bin("a[ ]b"), ext()),
        "ext_class_space",
        &[b"a b"],
    );
    assert_binaries(
        run(&t, bin("ab"), bin("a # c\nb"), ext()),
        "ext_line_comment",
        &[b"ab"],
    );
    assert_binaries(
        run(&t, bin("a#b"), bin(r"a\#b"), ext()),
        "ext_escaped_hash",
        &[b"a#b"],
    );
    assert_binaries(
        run(&t, bin("ab"), bin("a(?# note )b"), ext()),
        "ext_paren_comment",
        &[b"ab"],
    );
}

/// A genuinely bad inline pattern raises `error:badarg` from `re:run/3`, NOT
/// `nomatch`. OTP compiles the pattern with the same entry point as
/// `re:compile/2`, so a compile failure propagates as a raised `badarg`
/// (probed OTP 29.0.5: `re:run("abc","(unclosed",[])` -> `error:badarg`,
/// matching `re:replace`/`re:split`). DREAM previously degraded to `nomatch`.
#[test]
fn run_bad_inline_pattern_is_badarg() {
    let t = BifTable::new();
    for (label, pat) in [
        ("run_unbalanced_paren", "(unclosed"),
        ("run_bad_class_range", "[z-a]"),
        ("run_double_star", "a**"),
    ] {
        assert_badarg(run(&t, bin("abc"), bin(pat), list(vec![])), label);
    }
}

// ===========================================================================
// {newline, Type} option -- BEAM-compat divergence (previously unimplemented)
//
// All expected values probed against OTP 29.0.5 via `mise exec erlang -- erl`.
//
// The gap before this fix: `{newline, cr|lf|crlf|anycrlf|any}` was silently
// discarded, so DREAM always matched with the `lf`-only convention.
// Subjects containing `\r` diverged from OTP when a non-lf convention was
// specified.
//
// Convention semantics (from OTP docs and direct probes):
//   lf      -- `\n` is the line terminator (default). `^`/`$` (multiline)
//              anchor at `\n`; `.` does not match `\n`.
//   cr      -- `\r` is the line terminator. `^`/`$` anchor at `\r`;
//              `.` does not match `\r`. DREAM cannot express this faithfully
//              (the engine has no CR-only mode) -- surfaces as `notsup`.
//   crlf    -- `\r\n` is the line terminator. `^`/`$` anchor only at the
//              `\r\n` PAIR (NOT at bare `\r` or bare `\n`); `.` does not
//              match `\r\n` but DOES match bare `\r` or bare `\n`. DREAM
//              maps this to the engine `crlf` flag (which also treats bare
//              `\r`/`\n` as anchors -- a documented residual gap for mixed
//              line-ending subjects).
//   anycrlf -- `\r\n`, `\r`, or `\n` are each line terminators. `^`/`$`
//              anchor at any of them; `.` does not match `\r` or `\n`.
//              DREAM maps this to the engine `crlf` flag (exact match for
//              `.` and `^`/`$` semantics).
//   any     -- like anycrlf plus Unicode line separators (NEL `\x85`,
//              FF `\x0C`, LS U+2028, PS U+2029). DREAM cannot express this
//              faithfully -- surfaces as `notsup`.
// ===========================================================================

/// `{newline, lf}` (the default) -- DREAM's existing behaviour is correct.
/// Explicit `{newline, lf}` and the implicit default must agree.
/// Probed OTP 29.0.5:
///   re:run("first\nsecond","(?m)^second",[{newline,lf},{capture,first,index}]) -> {match,[{6,6}]}
///   re:run("first\rsecond","(?m)^second",[{newline,lf},{capture,first,index}]) -> nomatch
#[test]
fn newline_lf_default_correct() {
    let t = BifTable::new();
    // Explicit {newline, lf}: same as the default -- ^ anchors at \n only.
    assert_spans(
        run(
            &t,
            bin("first\nsecond"),
            bin("(?m)^second"),
            list(vec![
                tup(vec![atom("newline"), atom("lf")]),
                capture(atom("first"), "index"),
            ]),
        ),
        "newline_lf_matches_after_lf",
        &[(6, 6)],
    );
    // Bare \r does NOT act as a line terminator in lf mode.
    assert_nomatch(
        run(
            &t,
            bin("first\rsecond"),
            bin("(?m)^second"),
            list(vec![
                tup(vec![atom("newline"), atom("lf")]),
                capture(atom("first"), "index"),
            ]),
        ),
        "newline_lf_no_match_at_cr",
    );
    // Dollar before \n (multiline).
    // re:run("abc\ndef","(?m)abc$",[{newline,lf},{capture,first,index}]) -> {match,[{0,3}]}
    assert_spans(
        run(
            &t,
            bin("abc\ndef"),
            bin("(?m)abc$"),
            list(vec![
                tup(vec![atom("newline"), atom("lf")]),
                capture(atom("first"), "index"),
            ]),
        ),
        "newline_lf_dollar_before_lf",
        &[(0, 3)],
    );
    // . does NOT match \n in lf mode (no dotall).
    // re:run("\n",".",[{newline,lf},{capture,first,binary}]) -> nomatch
    assert_nomatch(
        run(
            &t,
            bin("\n"),
            bin("."),
            list(vec![
                tup(vec![atom("newline"), atom("lf")]),
                capture(atom("first"), "binary"),
            ]),
        ),
        "newline_lf_dot_no_lf",
    );
    // . DOES match \r in lf mode.
    // re:run("\r",".",[{newline,lf},{capture,first,binary}]) -> {match,[<<"\r">>]}
    assert_binaries(
        run(
            &t,
            bin("\r"),
            bin("."),
            list(vec![
                tup(vec![atom("newline"), atom("lf")]),
                capture(atom("first"), "binary"),
            ]),
        ),
        "newline_lf_dot_matches_cr",
        &[b"\r"],
    );
}

/// `{newline, anycrlf}` -- `\r\n`, `\r`, or `\n` all act as line terminators.
/// `^`/`$` (multiline) anchor at any of the three; `.` does not match `\r` or `\n`.
/// DREAM maps this to the engine's `crlf` flag (exact match).
///
/// Probed OTP 29.0.5:
///   re:run("first\r\nsecond","(?m)^second",[{newline,anycrlf},{capture,first,index}]) -> {match,[{7,6}]}
///   re:run("first\rsecond","(?m)^second",[{newline,anycrlf},{capture,first,index}])   -> {match,[{6,6}]}
///   re:run("first\nsecond","(?m)^second",[{newline,anycrlf},{capture,first,index}])   -> {match,[{6,6}]}
///   re:run("\r",".",[{newline,anycrlf},{capture,first,binary}]) -> nomatch
///   re:run("\n",".",[{newline,anycrlf},{capture,first,binary}]) -> nomatch
#[test]
fn newline_anycrlf_anchors_and_dot() {
    let t = BifTable::new();
    let nl_anycrlf = tup(vec![atom("newline"), atom("anycrlf")]);
    let cap_idx = capture(atom("first"), "index");
    let cap_bin = capture(atom("first"), "binary");

    // ^ matches after \r\n.
    assert_spans(
        run(
            &t,
            bin("first\r\nsecond"),
            bin("(?m)^second"),
            list(vec![nl_anycrlf.clone(), cap_idx.clone()]),
        ),
        "anycrlf_caret_after_crlf",
        &[(7, 6)],
    );
    // ^ matches after bare \r.
    assert_spans(
        run(
            &t,
            bin("first\rsecond"),
            bin("(?m)^second"),
            list(vec![nl_anycrlf.clone(), cap_idx.clone()]),
        ),
        "anycrlf_caret_after_cr",
        &[(6, 6)],
    );
    // ^ matches after bare \n.
    assert_spans(
        run(
            &t,
            bin("first\nsecond"),
            bin("(?m)^second"),
            list(vec![nl_anycrlf.clone(), cap_idx.clone()]),
        ),
        "anycrlf_caret_after_lf",
        &[(6, 6)],
    );
    // $ matches before \r\n.
    // re:run("abc\r\ndef","(?m)abc$",[{newline,anycrlf},{capture,first,index}]) -> {match,[{0,3}]}
    assert_spans(
        run(
            &t,
            bin("abc\r\ndef"),
            bin("(?m)abc$"),
            list(vec![nl_anycrlf.clone(), cap_idx.clone()]),
        ),
        "anycrlf_dollar_before_crlf",
        &[(0, 3)],
    );
    // $ matches before bare \r.
    // re:run("abc\rdef","(?m)abc$",[{newline,anycrlf},{capture,first,index}]) -> {match,[{0,3}]}
    assert_spans(
        run(
            &t,
            bin("abc\rdef"),
            bin("(?m)abc$"),
            list(vec![nl_anycrlf.clone(), cap_idx.clone()]),
        ),
        "anycrlf_dollar_before_cr",
        &[(0, 3)],
    );
    // . does NOT match \r.
    // re:run("\r",".",[{newline,anycrlf},{capture,first,binary}]) -> nomatch
    assert_nomatch(
        run(
            &t,
            bin("\r"),
            bin("."),
            list(vec![nl_anycrlf.clone(), cap_bin.clone()]),
        ),
        "anycrlf_dot_no_cr",
    );
    // . does NOT match \n.
    // re:run("\n",".",[{newline,anycrlf},{capture,first,binary}]) -> nomatch
    assert_nomatch(
        run(
            &t,
            bin("\n"),
            bin("."),
            list(vec![nl_anycrlf.clone(), cap_bin.clone()]),
        ),
        "anycrlf_dot_no_lf",
    );
    // . DOES match a non-newline char.
    // re:run("x",".",[{newline,anycrlf},{capture,first,binary}]) -> {match,[<<"x">>]}
    assert_binaries(
        run(
            &t,
            bin("x"),
            bin("."),
            list(vec![nl_anycrlf.clone(), cap_bin.clone()]),
        ),
        "anycrlf_dot_non_newline",
        &[b"x"],
    );
    // .+ on "a\r\nb" stops at \r.
    // re:run("a\r\nb",".+",[{newline,anycrlf},{capture,first,binary}]) -> {match,[<<"a">>]}
    assert_binaries(
        run(
            &t,
            bin("a\r\nb"),
            bin(".+"),
            list(vec![nl_anycrlf.clone(), cap_bin.clone()]),
        ),
        "anycrlf_dotplus_stops_at_cr",
        &[b"a"],
    );
    // anycrlf does NOT anchor at Unicode line separators (NEL = 0x85).
    // re:run(<<"a",16#85,"b">>,"(?m)^b",[{newline,anycrlf},{capture,first,index}]) -> nomatch
    assert_nomatch(
        run(
            &t,
            binb(b"a\x85b"),
            bin("(?m)^b"),
            list(vec![nl_anycrlf.clone(), cap_idx.clone()]),
        ),
        "anycrlf_no_nel_anchor",
    );
    // compile-time {newline, anycrlf} also works.
    // {ok,MP} = re:compile("(?m)^second",[{newline,anycrlf}]),
    // re:run("first\r\nsecond",MP,[{capture,first,index}]) -> {match,[{7,6}]}
    let mp_result = compile(
        &t,
        bin("(?m)^second"),
        list(vec![tup(vec![atom("newline"), atom("anycrlf")])]),
    );
    let mp = match mp_result.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "ok") => es[1].clone(),
        _ => panic!("expected {{ok, MP}}, got {mp_result:?}"),
    };
    assert_spans(
        run(
            &t,
            bin("first\r\nsecond"),
            mp,
            list(vec![capture(atom("first"), "index")]),
        ),
        "anycrlf_compiled_mp",
        &[(7, 6)],
    );
}

/// `{newline, crlf}` -- STRICT: only `\r\n` is a line terminator.
/// `^`/`$` (multiline) anchor ONLY at `\r\n` (NOT at bare `\r` or `\n`).
/// `.` does not match the `\r\n` pair but DOES match bare `\r` or bare `\n`.
///
/// DREAM maps this to the engine `crlf` flag as an approximation: the flag
/// treats bare `\r` and bare `\n` as anchors too (the same as `anycrlf`).
/// This is a documented residual gap for mixed line-ending subjects. For
/// well-formed Windows text (only `\r\n` terminators) the behaviour is correct.
///
/// Probed OTP 29.0.5:
///   re:run("first\r\nsecond","(?m)^second",[{newline,crlf},{capture,first,index}]) -> {match,[{7,6}]}
///   re:run("first\rsecond", "(?m)^second",[{newline,crlf},{capture,first,index}]) -> nomatch
///   re:run("first\nsecond", "(?m)^second",[{newline,crlf},{capture,first,index}]) -> nomatch
///   re:run("a\r\nb",".+",[{newline,crlf},{capture,first,binary}]) -> {match,[<<"a">>]}
///   re:run("\r",".",[{newline,crlf},{capture,first,binary}])     -> {match,[<<"\r">>]}
///   re:run("\n",".",[{newline,crlf},{capture,first,binary}])     -> {match,[<<"\n">>]}
///
/// The DREAM approximation (crlf engine flag) agrees with OTP on:
///   - ^ anchoring after \r\n -> CORRECT
///   - .+ stopping at \r in a\r\n -> CORRECT (engine skips both \r and \n)
///   - . matching bare \r and \n -> HAS RESIDUAL GAP (engine skips them too)
///
/// Tests below assert the CORRECT OTP values for the common cases. The residual
/// gap (bare-\r and bare-\n anchoring) is tested and documented separately.
#[test]
fn newline_crlf_common_cases() {
    let t = BifTable::new();
    let nl_crlf = tup(vec![atom("newline"), atom("crlf")]);
    let cap_idx = capture(atom("first"), "index");
    let cap_bin = capture(atom("first"), "binary");

    // ^ matches after \r\n: correct.
    // re:run("first\r\nsecond","(?m)^second",[{newline,crlf},{capture,first,index}]) -> {match,[{7,6}]}
    assert_spans(
        run(
            &t,
            bin("first\r\nsecond"),
            bin("(?m)^second"),
            list(vec![nl_crlf.clone(), cap_idx.clone()]),
        ),
        "crlf_caret_after_crlf",
        &[(7, 6)],
    );
    // $ matches before \r\n: correct.
    // re:run("abc\r\ndef","(?m)abc$",[{newline,crlf},{capture,first,index}]) -> {match,[{0,3}]}
    assert_spans(
        run(
            &t,
            bin("abc\r\ndef"),
            bin("(?m)abc$"),
            list(vec![nl_crlf.clone(), cap_idx.clone()]),
        ),
        "crlf_dollar_before_crlf",
        &[(0, 3)],
    );
    // .+ on "a\r\nb" stops at \r (the start of the \r\n pair): correct.
    // re:run("a\r\nb",".+",[{newline,crlf},{capture,first,binary}]) -> {match,[<<"a">>]}
    assert_binaries(
        run(
            &t,
            bin("a\r\nb"),
            bin(".+"),
            list(vec![nl_crlf.clone(), cap_bin.clone()]),
        ),
        "crlf_dotplus_stops_at_crlf",
        &[b"a"],
    );
    // compile-time {newline, crlf} also works for the common case.
    // {ok,MP} = re:compile("(?m)^second",[{newline,crlf}]),
    // re:run("first\r\nsecond",MP,[{capture,first,index}]) -> {match,[{7,6}]}
    let mp_result = compile(
        &t,
        bin("(?m)^second"),
        list(vec![tup(vec![atom("newline"), atom("crlf")])]),
    );
    let mp = match mp_result.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "ok") => es[1].clone(),
        _ => panic!("expected {{ok, MP}}, got {mp_result:?}"),
    };
    assert_spans(
        run(
            &t,
            bin("first\r\nsecond"),
            mp,
            list(vec![capture(atom("first"), "index")]),
        ),
        "crlf_compiled_mp_caret",
        &[(7, 6)],
    );
}

/// `{newline, cr}` and `{newline, any}` -- DREAM cannot express these
/// faithfully. The engine has no CR-only newline mode and no Unicode-
/// line-separator mode. Using the `lf` default silently returns WRONG
/// matches (e.g. "first\nsecond" with `{newline, cr}` and `(?m)^second`
/// should be `nomatch` but the `lf` default would return a match).
///
/// The honest-error contract: `re:compile` with these conventions returns
/// a `{error, {Charlist, 0}}` tuple (NOT `{ok, MP}`). The inline-pattern
/// run path raises `badarg`; `nomatch` would incorrectly claim that a
/// successfully understood pattern did not match.
///
/// OTP 29.0.5 SUCCEEDS with these (native PCRE2 support):
///   re:run("first\rsecond","(?m)^second",[{newline,cr}]) -> {match,[{6,6}]}
///   re:run(<<"a",16#85,"b">>,"(?m)^b",[{newline,any}])  -> {match,[{2,1}]}
///
/// DREAM cannot match OTP here; the honest-error contract is documented
/// as a bounded gap in `docs/process/backlog.md`.
///
/// Default-path (fancy-regex) behaviour only. The opt-in `c-pcre2` feature
/// CLOSES this gap -- libpcre2 supports `{newline, cr|any}` natively and matches
/// OTP byte-for-byte (verified in the `re_c_pcre2_differential` test) -- so this
/// honest-rejection contract holds only when the feature is off.
#[cfg(not(feature = "c-pcre2"))]
#[test]
fn newline_cr_and_any_are_notsup() {
    let t = BifTable::new();

    // {newline, cr}: unsupported -> {error, {Charlist, 0}} on compile (not {ok, MP}).
    // OTP returns {ok, MP}; DREAM returns an honest error tuple.
    let r = compile(
        &t,
        bin("(?m)^second"),
        list(vec![tup(vec![atom("newline"), atom("cr")])]),
    );
    assert!(
        matches!(r.view(), ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "error")),
        "newline_cr_compile_notsup: expected {{error, _}}, got {r:?}"
    );

    // {newline, cr}: unsupported on run inline-pattern path -> badarg.
    assert_badarg(
        run(
            &t,
            bin("first\rsecond"),
            bin("(?m)^second"),
            list(vec![
                tup(vec![atom("newline"), atom("cr")]),
                capture(atom("first"), "index"),
            ]),
        ),
        "newline_cr_run_badarg",
    );

    // IMPORTANT: without the fix DREAM would silently give a WRONG match here
    // (treating \n as the separator when \r is requested). Verify: "first\nsecond"
    // with {newline,cr} should give nomatch (OTP: nomatch). DREAM must not give
    // a wrong {match, ...} by silently falling back to lf mode.
    assert_badarg(
        run(
            &t,
            bin("first\nsecond"),
            bin("(?m)^second"),
            list(vec![
                tup(vec![atom("newline"), atom("cr")]),
                capture(atom("first"), "index"),
            ]),
        ),
        "newline_cr_run_lf_subject_badarg",
    );

    // {newline, any}: unsupported -> {error, {Charlist, 0}} on compile.
    let r2 = compile(
        &t,
        bin("(?m)^b"),
        list(vec![tup(vec![atom("newline"), atom("any")])]),
    );
    assert!(
        matches!(r2.view(), ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "error")),
        "newline_any_compile_notsup: expected {{error, _}}, got {r2:?}"
    );

    // {newline, any}: unsupported on run path -> badarg.
    // (subject bytes: "a" ++ [0x85] ++ "b" where 0x85 = NEL)
    assert_badarg(
        run(
            &t,
            binb(b"a\x85b"),
            bin("(?m)^b"),
            list(vec![tup(vec![atom("newline"), atom("any")])]),
        ),
        "newline_any_run_badarg",
    );
}

// ---------------------------------------------------------------------------
// Compiled-pattern term_to_binary / binary_to_term round-trip
//
// OTP 29.0.5 (live oracle): `re:compile/1` returns a magic-ref MP
// `{re_pattern,_,_,_,#Ref<...>}`; `term_to_binary` serialises only the ref
// identity (~55 bytes, no compiled program), and `binary_to_term` re-attaches
// the rehydrated ref to the still-live magic binary in the node. So an
// in-session round-trip runs and matches the direct run:
//
//   P = re:compile("a.c"), P2 = binary_to_term(term_to_binary(P)),
//   re:run("abc", P2) =:= re:run("abc", P)  ==>  {match,[{0,3}]}
//
// but a pattern whose program has been garbage-collected (or whose compiling
// process has died) fails with `badarg` even in the same session -- there is no
// live program to re-attach to. Both legs are pinned below.
// ---------------------------------------------------------------------------

/// Extract element `i` (0-based) of a tuple term.
fn elem(t: &Term, i: usize) -> Term {
    match t.view() {
        ReprView::Tuple(es) => es[i].clone(),
        _ => panic!("expected tuple, got {t:?}"),
    }
}

/// `{ok, MP}` -> `MP` (compile via the BIF, then unwrap).
fn compile_mp(t: &BifTable, pat: Term, opts: Term) -> Term {
    let okp = compile(t, pat, opts);
    assert!(
        is_atom(&elem(&okp, 0), "ok"),
        "compile_mp: expected {{ok, MP}}, got {okp:?}"
    );
    elem(&okp, 1)
}

// The `erlang:binary_to_term/1` BIF wants process context (atom-table interning
// + reduction accounting) the plain dispatch harness cannot supply, so the
// round-trip drives the ETF codec directly -- exactly what those BIFs delegate
// to (`encode_term` -> `dreamvm_etf::term_to_binary_opts`; the `binary_to_term`
// BIF -> `dreamvm_etf::binary_to_term`). The `re_pattern` atom already exists in
// the global table from the compile step, so decode resolves it.
fn roundtrip_etf(mp: &Term) -> Term {
    let bytes = dreamvm_etf::term_to_binary(mp).expect("term_to_binary");
    dreamvm_etf::binary_to_term(&bytes).expect("binary_to_term")
}

#[test]
fn compiled_pattern_survives_term_to_binary_roundtrip() {
    let t = BifTable::default();

    // (pattern, options, subject) triples, incl. capture groups + compile opts.
    let cases: &[(&str, Term, &str)] = &[
        ("a.c", list(vec![]), "abc"),
        ("(a)(b)c", list(vec![]), "abc"),
        ("A.C", list(vec![atom("caseless")]), "abc"),
        ("foo(?=bar)", list(vec![]), "foobar"),
        ("\\d+", list(vec![]), "x123y"),
    ];

    for (pat, opts, subj) in cases {
        let mp = compile_mp(&t, bin(pat), opts.clone());

        // Direct run on the live MP.
        let direct = term_of(run(&t, bin(subj), mp.clone(), list(vec![])), "direct");

        // Round-trip the MP through the external term format, then run again.
        let mp2 = roundtrip_etf(&mp);
        // Shape parity: still a 5-tuple {re_pattern,...} with a ref at elem 5.
        assert!(
            matches!(mp2.view(), ReprView::Tuple(es) if es.len() == 5 && is_atom(&es[0], "re_pattern")),
            "{pat}: rehydrated MP lost its {{re_pattern,...}} shape: {mp2:?}"
        );
        let roundtripped = term_of(run(&t, bin(subj), mp2, list(vec![])), "roundtripped");

        // The rehydrated run must equal the direct run exactly (compare via the
        // canonical external encoding, engine-repr-agnostic).
        assert_eq!(
            dreamvm_etf::term_to_binary(&direct).expect("encode direct"),
            dreamvm_etf::term_to_binary(&roundtripped).expect("encode roundtripped"),
            "{pat}: rehydrated re:run diverged from direct re:run \
             (direct={direct:?}, roundtripped={roundtripped:?})"
        );
        // And it must actually match (not both-nomatch by accident).
        assert!(
            matches!(direct.view(), ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "match")),
            "{pat}: expected a {{match, _}} for this fixture, got {direct:?}"
        );
    }
}

#[test]
fn rehydrated_pattern_with_dropped_program_is_badarg() {
    // OTP-faithful negative: once the compiled program is gone, a rehydrated ref
    // is a program-less ref and re:run raises badarg (verified vs OTP 29.0.5:
    // child-compiled / GC'd programs badarg even in-session).
    let t = BifTable::default();

    // Serialise the MP, then let every strong handle to the program drop.
    let bytes = {
        let mp = compile_mp(&t, bin("a.c"), list(vec![]));
        dreamvm_etf::term_to_binary(&mp).expect("term_to_binary")
        // `mp` (the sole strong Arc to the CompiledRegex) drops here.
    };

    let mp2 = dreamvm_etf::binary_to_term(&bytes).expect("binary_to_term");
    match run(&t, bin("abc"), mp2, list(vec![])) {
        Outcome::Badarg => {}
        Outcome::Term(term) => {
            panic!("rehydrated MP with a dropped program must raise badarg, got {term:?}")
        }
    }
}

// ===========================================================================
// Pure-Rust PCRE2-residue closures (w17): `\R` BSR modes, default `$` /
// `\Z` end-anchor semantics, and `dollar_endonly`. Every expected value below
// was probed directly against OTP 29.0.5 (PCRE2) via `escript`. See the
// `re.rs` module docs for the engine mapping and the honest-error boundary.
// ===========================================================================

/// `\R` (any-newline) under the DEFAULT `bsr_unicode`: matches CR, LF, the CRLF
/// pair, and the extra Unicode line breaks (VT, FF, NEL, LS, PS). `fancy-regex`
/// supports `\R` natively as exactly this set, so DREAM matches OTP without a
/// rewrite (the pre-w17 "notsup" label was stale).
///
/// OTP 29.0.5:
///   re:run("a\r\nb","\\R",[{capture,all,index}]) -> {match,[{1,2}]}
///   re:run("a\rb","\\R",...)  -> {match,[{1,1}]}
///   re:run("a\nb","\\R",...)  -> {match,[{1,1}]}
///   re:run("a\vb","\\R",...)  -> {match,[{1,1}]}   (VT is in the unicode set)
///   re:run("a\fb","\\R",...)  -> {match,[{1,1}]}   (FF is in the unicode set)
///   re:run("\r\n","\\R",...)  -> {match,[{0,2}]}   (atomic: never split)
#[test]
fn backslash_r_default_bsr_unicode() {
    let t = BifTable::new();
    let cap = capture(atom("all"), "index");
    let go = |subj: &[u8]| run(&t, binb(subj), bin("\\R"), list(vec![cap.clone()]));

    assert_spans(go(b"a\r\nb"), "R_crlf", &[(1, 2)]);
    assert_spans(go(b"a\rb"), "R_cr", &[(1, 1)]);
    assert_spans(go(b"a\nb"), "R_lf", &[(1, 1)]);
    assert_spans(go(b"a\x0bb"), "R_vt", &[(1, 1)]);
    assert_spans(go(b"a\x0cb"), "R_ff", &[(1, 1)]);
    assert_spans(go(b"\r\n"), "R_atomic_pair", &[(0, 2)]);
    // Explicit bsr_unicode agrees with the default.
    assert_spans(
        run(
            &t,
            binb(b"a\x0bb"),
            bin("\\R"),
            list(vec![atom("bsr_unicode"), cap.clone()]),
        ),
        "R_bsr_unicode_vt",
        &[(1, 1)],
    );
}

/// `bsr_anycrlf` restricts `\R` to CR, LF, and the CRLF pair ONLY. The extra
/// Unicode line breaks (VT/FF/NEL/LS/PS) no longer match. DREAM rewrites `\R`
/// to the atomic group `(?>\r\n|[\r\n])`.
///
/// OTP 29.0.5:
///   re:run("a\vb","\\R",[bsr_anycrlf,...])   -> nomatch      (VT excluded)
///   re:run("a\r\nb","\\R",[bsr_anycrlf,...]) -> {match,[{1,2}]}
///   re:run("a\rb","\\R",[bsr_anycrlf,...])   -> {match,[{1,1}]}
///   re:run("a\nb","\\R",[bsr_anycrlf,...])   -> {match,[{1,1}]}
///   re:split("a\r\nb\nc\rd","\\R",[bsr_anycrlf,{return,binary}]) -> [a,b,c,d]
///   re:split("a\vb","\\R",[bsr_anycrlf,{return,binary}])         -> [<<"a\vb">>]
#[test]
fn backslash_r_bsr_anycrlf_restricts() {
    let t = BifTable::new();
    let cap = capture(atom("all"), "index");
    let go = |subj: &[u8]| {
        run(
            &t,
            binb(subj),
            bin("\\R"),
            list(vec![atom("bsr_anycrlf"), cap.clone()]),
        )
    };

    assert_nomatch(go(b"a\x0bb"), "anycrlf_R_vt_nomatch");
    assert_nomatch(go(b"a\x0cb"), "anycrlf_R_ff_nomatch");
    assert_spans(go(b"a\r\nb"), "anycrlf_R_crlf", &[(1, 2)]);
    assert_spans(go(b"a\rb"), "anycrlf_R_cr", &[(1, 1)]);
    assert_spans(go(b"a\nb"), "anycrlf_R_lf", &[(1, 1)]);

    // Compiled-MP path carries the bsr rewrite too.
    let mp_res = compile(&t, bin("\\R"), list(vec![atom("bsr_anycrlf")]));
    let mp = match mp_res.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "ok") => es[1].clone(),
        _ => panic!("expected {{ok, MP}}, got {mp_res:?}"),
    };
    assert_nomatch(
        run(&t, binb(b"a\x0bb"), mp, list(vec![cap.clone()])),
        "anycrlf_R_compiled_vt_nomatch",
    );

    // re:split on any-newline, restricted to CR/LF/CRLF.
    assert_split(
        t_split(
            &t,
            "a\r\nb\nc\rd",
            "\\R",
            vec![atom("bsr_anycrlf"), ret("binary")],
        ),
        "anycrlf_R_split",
        &[b"a", b"b", b"c", b"d"],
    );
    // A VT is not a separator under bsr_anycrlf, so the subject is intact.
    assert_split(
        t_split(
            &t,
            "a\x0bb",
            "\\R",
            vec![atom("bsr_anycrlf"), ret("binary")],
        ),
        "anycrlf_R_split_vt_kept",
        &[b"a\x0bb"],
    );
}

/// DEFAULT bare `$` (no `multiline`, no `dollar_endonly`) matches at the end of
/// the subject OR immediately before a SINGLE trailing newline -- PCRE2's
/// default (== Perl `\Z`). `fancy-regex`'s non-multiline `$` is `\z` (absolute
/// end only), so DREAM rewrites `$` to the zero-width lookahead `(?=\n?\z)`.
/// This closes a common-case BEAM-compat gap (`Foo$` on `"Foo\n"`).
///
/// OTP 29.0.5:
///   re:run("a","a$")        -> {match,[{0,1}]}
///   re:run("a\n","a$")      -> {match,[{0,1}]}   (before the final \n)
///   re:run("a\n\n","a$")    -> nomatch           (only ONE trailing \n)
///   re:run("a\nb","a$")     -> nomatch           (\n not at the end)
///   re:run("a\r\n","a$")    -> nomatch           (lf convention: final is \n,
///                                                 preceded by \r, not at a$'s end)
///   re:run("hello\n","^hello$")   -> {match,[{0,5}]}
///   re:run("hello\n\n","^hello$") -> nomatch
///   re:run("a\n","(?s)a.$")       -> {match,[{0,2}]}  (dotall . eats \n)
///   re:run("foo\nbar","\\w+$",[global]) -> {match,[[{4,3}]]}  (only trailing word)
#[test]
fn dollar_default_matches_before_trailing_newline() {
    let t = BifTable::new();
    let cap = capture(atom("all"), "index");
    let go = |subj: &[u8], pat: &str| run(&t, binb(subj), bin(pat), list(vec![cap.clone()]));

    assert_spans(go(b"a", "a$"), "dollar_end", &[(0, 1)]);
    assert_spans(go(b"a\n", "a$"), "dollar_before_final_nl", &[(0, 1)]);
    assert_nomatch(go(b"a\n\n", "a$"), "dollar_two_trailing_nl");
    assert_nomatch(go(b"a\nb", "a$"), "dollar_nl_not_at_end");
    assert_nomatch(go(b"a\r\n", "a$"), "dollar_trailing_crlf_lf_conv");
    assert_spans(
        go(b"hello\n", "^hello$"),
        "caret_dollar_before_nl",
        &[(0, 5)],
    );
    assert_nomatch(go(b"hello\n\n", "^hello$"), "caret_dollar_two_nl");
    assert_spans(go(b"a\n", "(?s)a.$"), "dollar_dotall", &[(0, 2)]);

    // global: `$` still anchors only at the real end / before a final newline.
    assert_global_spans(
        run(
            &t,
            bin("foo\nbar"),
            bin("\\w+$"),
            list(vec![atom("global"), cap.clone()]),
        ),
        "dollar_global_word",
        &[vec![(4, 3)]],
    );
}

/// `\Z` (end of subject, or before a final newline -- independent of
/// `multiline`). `fancy-regex` has no `\Z`; DREAM rewrites it to `(?=\n?\z)`.
///
/// OTP 29.0.5:
///   re:run("a","a\\Z")     -> {match,[{0,1}]}
///   re:run("a\n","a\\Z")   -> {match,[{0,1}]}
///   re:run("a\n\n","a\\Z") -> nomatch
#[test]
fn backslash_bigz_end_anchor() {
    let t = BifTable::new();
    let cap = capture(atom("all"), "index");
    let go = |subj: &[u8]| run(&t, binb(subj), bin("a\\Z"), list(vec![cap.clone()]));

    assert_spans(go(b"a"), "bigz_end", &[(0, 1)]);
    assert_spans(go(b"a\n"), "bigz_before_final_nl", &[(0, 1)]);
    assert_nomatch(go(b"a\n\n"), "bigz_two_trailing_nl");
}

/// `dollar_endonly` restricts bare `$` to the ABSOLUTE end (no match before a
/// trailing newline). DREAM's engine `$` is `\z`, so the option is honoured by
/// SUPPRESSING the default before-trailing-newline rewrite. Ignored under
/// `multiline` (exactly like PCRE2 -- `$` still anchors per-line there).
///
/// OTP 29.0.5:
///   re:run("a\n","a$",[dollar_endonly]) -> nomatch
///   re:run("a","a$",[dollar_endonly])   -> {match,[{0,1}]}
///   re:run("a\nb","(?m)a$",[dollar_endonly]) -> {match,[{0,1}]} (multiline wins)
#[test]
fn dollar_endonly_restricts_to_absolute_end() {
    let t = BifTable::new();
    let cap = capture(atom("all"), "index");

    assert_nomatch(
        run(
            &t,
            bin("a\n"),
            bin("a$"),
            list(vec![atom("dollar_endonly"), cap.clone()]),
        ),
        "dollar_endonly_trailing_nl",
    );
    assert_spans(
        run(
            &t,
            bin("a"),
            bin("a$"),
            list(vec![atom("dollar_endonly"), cap.clone()]),
        ),
        "dollar_endonly_at_end",
        &[(0, 1)],
    );
    // multiline overrides dollar_endonly: `$` anchors before the interior \n.
    assert_spans(
        run(
            &t,
            bin("a\nb"),
            bin("(?m)a$"),
            list(vec![atom("dollar_endonly"), cap.clone()]),
        ),
        "dollar_endonly_multiline_wins",
        &[(0, 1)],
    );
}

/// Regression guard: `multiline` `$` still anchors at every interior newline
/// (the default-`$` rewrite is suppressed under `multiline`), and the inline
/// `(?m)` form behaves identically.
///
/// OTP 29.0.5:
///   re:run("a\nb","a$",[multiline]) -> {match,[{0,1}]}
///   re:run("a\nb","(?m)a$")         -> {match,[{0,1}]}
///   re:run("x\nfoo\ny","(?m)^foo$") -> {match,[{2,3}]}
#[test]
fn dollar_multiline_unaffected() {
    let t = BifTable::new();
    let cap = capture(atom("all"), "index");

    assert_spans(
        run(
            &t,
            bin("a\nb"),
            bin("a$"),
            list(vec![atom("multiline"), cap.clone()]),
        ),
        "multiline_flag_dollar",
        &[(0, 1)],
    );
    assert_spans(
        run(&t, bin("a\nb"), bin("(?m)a$"), list(vec![cap.clone()])),
        "inline_m_dollar",
        &[(0, 1)],
    );
    assert_spans(
        run(
            &t,
            bin("x\nfoo\ny"),
            bin("(?m)^foo$"),
            list(vec![cap.clone()]),
        ),
        "inline_m_caret_dollar",
        &[(2, 3)],
    );
}

/// `$` is literal inside a character class and when backslash-escaped, so the
/// end-anchor rewrite must leave those untouched.
///
/// OTP 29.0.5:
///   re:run("a$b","a[$]b")  -> {match,[{0,3}]}
///   re:run("a$b","a\\$b")  -> {match,[{0,3}]}
///   re:run("ab","a[$]b")   -> nomatch
#[test]
fn dollar_literal_in_class_and_escaped_untouched() {
    let t = BifTable::new();
    let cap = capture(atom("all"), "index");

    assert_spans(
        run(&t, bin("a$b"), bin("a[$]b"), list(vec![cap.clone()])),
        "dollar_in_class",
        &[(0, 3)],
    );
    assert_spans(
        run(&t, bin("a$b"), bin("a\\$b"), list(vec![cap.clone()])),
        "dollar_escaped",
        &[(0, 3)],
    );
    assert_nomatch(
        run(&t, bin("ab"), bin("a[$]b"), list(vec![cap.clone()])),
        "dollar_in_class_nomatch",
    );
}
