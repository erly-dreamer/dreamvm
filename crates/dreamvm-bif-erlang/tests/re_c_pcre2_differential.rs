//! Differential oracle for the opt-in `c-pcre2` `re` backend (ADR 0021).
//!
//! Compiled ONLY with `--features c-pcre2`; empty otherwise. Drives DREAM's
//! `re` BIFs via `BifTable::dispatch` and asserts byte-exact equality with what
//! OTP 29 (the `mise.toml`-pinned reference, itself PCRE2-backed) produces on the
//! same input, for the genuinely C-only tail that the default `fancy-regex`
//! engine cannot match faithfully:
//!
//! - `{newline, cr}` / `{newline, any}` and strict `{newline, crlf}`,
//! - `\X` (extended grapheme clusters),
//! - `(?R)` / `(?0)` whole-pattern recursion, subroutine calls, `(?(DEFINE)...)`,
//! - `dupnames` (duplicate named groups).
//!
//! Plus spot-checks that COMMON patterns still match through the feature build
//! (they route to the unchanged fancy path, so this guards the routing).
//!
//! Provenance: expected values probed directly against OTP 29.0.1. Regenerate by
//! re-running the equivalent `re:run/replace/split` calls under `mise exec -- erl`
//! and transcribing the `~w` output. Do not hand-edit to make DREAM pass -- fix
//! DREAM (ADR 0008).
#![cfg(feature = "c-pcre2")]

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Term builders
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
}
fn bin(s: &str) -> Term {
    Term::binary(s.as_bytes().to_vec())
}
fn binb(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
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
fn cap(spec: Term, ty: &str) -> Term {
    tup(vec![atom("capture"), spec, atom(ty)])
}
fn newline(ty: &str) -> Term {
    tup(vec![atom("newline"), atom(ty)])
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

fn call(t: &BifTable, m: &str, f: &str, ar: u32, args: &[Term]) -> Term {
    let r = t
        .lookup(m, f, ar)
        .unwrap_or_else(|| panic!("{m}:{f}/{ar} in BifTable"));
    match t.dispatch(r, args) {
        NativeOutcome::Return(term) => term,
        other => panic!("{m}:{f}/{ar}: expected synchronous Return, got {other:?}"),
    }
}
fn run(t: &BifTable, subj: Term, re: Term, opts: Term) -> Term {
    call(t, "re", "run", 3, &[subj, re, opts])
}
fn replace(t: &BifTable, subj: Term, re: Term, rep: Term, opts: Term) -> Term {
    call(t, "re", "replace", 4, &[subj, re, rep, opts])
}
fn split(t: &BifTable, subj: Term, re: Term, opts: Term) -> Term {
    call(t, "re", "split", 3, &[subj, re, opts])
}

// ---------------------------------------------------------------------------
// Render a result Term to OTP `~w` text, for the shapes these cases produce
// (atoms, integers, tuples, lists, binaries). Comparing rendered strings keeps
// the expected values readable as the exact OTP transcript.
// ---------------------------------------------------------------------------

fn render(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        ReprView::Int(n) => n.to_string(),
        ReprView::Binary(b) => {
            let inner = b
                .iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(",");
            format!("<<{inner}>>")
        }
        ReprView::Nil => "[]".to_owned(),
        ReprView::Tuple(elems) => {
            let inner = elems.iter().map(render).collect::<Vec<_>>().join(",");
            format!("{{{inner}}}")
        }
        ReprView::Cons(_, _) => {
            // Render a proper list `[e0,e1,...]`.
            let mut items = Vec::new();
            let mut cur = t.clone();
            loop {
                match cur.into_repr_owned() {
                    dreamvm_term::ReprOwned::Nil => break,
                    dreamvm_term::ReprOwned::Cons(h, tl) => {
                        items.push(render(&h));
                        cur = tl;
                    }
                    other => panic!(
                        "improper list in render: {:?}",
                        Term::from_repr_owned(other)
                    ),
                }
            }
            format!("[{}]", items.join(","))
        }
        other => panic!("render: unsupported term {other:?}"),
    }
}

fn check(t: &BifTable, label: &str, got: Term, expected_otp: &str) {
    let rendered = render(&got);
    assert_eq!(
        rendered, expected_otp,
        "{label}: DREAM c-pcre2 diverged from OTP 29.0.1"
    );
    let _ = t;
}

// U+2028 LINE SEPARATOR, UTF-8.
const LS: &[u8] = &[0xE2, 0x80, 0xA8];
// "e" + U+0301 COMBINING ACUTE ACCENT (one grapheme cluster), UTF-8.
const E_ACUTE: &[u8] = &[b'e', 0xCC, 0x81];

#[test]
fn newline_cr_any_crlf_match_otp() {
    let t = BifTable::new();

    // {newline, cr}: \r is the line terminator; ^ anchors after it, . skips it.
    check(
        &t,
        "nl_cr_caret",
        run(
            &t,
            bin("a\rb"),
            bin("^b"),
            list(vec![
                atom("multiline"),
                newline("cr"),
                cap(atom("all"), "index"),
            ]),
        ),
        "{match,[{2,1}]}",
    );
    check(
        &t,
        "nl_cr_dot",
        run(
            &t,
            bin("a\rb"),
            bin("."),
            list(vec![
                newline("cr"),
                atom("global"),
                cap(atom("all"), "index"),
            ]),
        ),
        "{match,[[{0,1}],[{2,1}]]}",
    );

    // {newline, any}: a Unicode line separator (U+2028) terminates lines.
    let mut a_ls_b = vec![b'a'];
    a_ls_b.extend_from_slice(LS);
    a_ls_b.push(b'b');
    check(
        &t,
        "nl_any_dot",
        run(
            &t,
            binb(&a_ls_b),
            bin("."),
            list(vec![
                atom("unicode"),
                newline("any"),
                atom("global"),
                cap(atom("all"), "index"),
            ]),
        ),
        "{match,[[{0,1}],[{4,1}]]}",
    );
    check(
        &t,
        "nl_any_caret",
        run(
            &t,
            binb(&a_ls_b),
            bin("^b"),
            list(vec![
                atom("unicode"),
                atom("multiline"),
                newline("any"),
                cap(atom("all"), "index"),
            ]),
        ),
        "{match,[{4,1}]}",
    );

    // strict {newline, crlf}: bare \n is NOT a terminator; `.` matches it. This
    // is exactly where the default fancy-regex crlf approximation diverges.
    check(
        &t,
        "nl_crlf_dot_bare_nl",
        run(
            &t,
            bin("a\nb"),
            bin("."),
            list(vec![
                newline("crlf"),
                atom("global"),
                cap(atom("all"), "index"),
            ]),
        ),
        "{match,[[{0,1}],[{1,1}],[{2,1}]]}",
    );
}

#[test]
fn grapheme_cluster_match_otp() {
    let t = BifTable::new();
    let mut subj = E_ACUTE.to_vec();
    subj.push(b'x');
    check(
        &t,
        "graphemeX_index",
        run(
            &t,
            binb(&subj),
            bin(r"\X"),
            list(vec![
                atom("unicode"),
                atom("global"),
                cap(atom("all"), "index"),
            ]),
        ),
        "{match,[[{0,3}],[{3,1}]]}",
    );
    check(
        &t,
        "graphemeX_binary",
        run(
            &t,
            binb(&subj),
            bin(r"\X"),
            list(vec![atom("unicode"), cap(atom("all"), "binary")]),
        ),
        "{match,[<<101,204,129>>]}",
    );
    // split on \X (trim): every char is a separator -> empty result.
    check(
        &t,
        "splitX",
        split(
            &t,
            binb(&subj),
            bin(r"\X"),
            list(vec![
                atom("unicode"),
                tup(vec![atom("return"), atom("binary")]),
                atom("trim"),
            ]),
        ),
        "[]",
    );
}

#[test]
fn recursion_subroutine_define_match_otp() {
    let t = BifTable::new();
    // (?R) whole-pattern recursion over balanced parens.
    check(
        &t,
        "recursionR",
        run(
            &t,
            bin("(a(b)c)"),
            bin(r"\((?:[^()]|(?R))*\)"),
            list(vec![cap(atom("all"), "index")]),
        ),
        "{match,[{0,7}]}",
    );
    // (?0) is the same as (?R).
    check(
        &t,
        "recursion0",
        run(
            &t,
            bin("(a(b)c)"),
            bin(r"\((?:[^()]|(?0))*\)"),
            list(vec![cap(atom("all"), "index")]),
        ),
        "{match,[{0,7}]}",
    );
    // Numeric subroutine call (?1).
    check(
        &t,
        "subroutine1",
        run(
            &t,
            bin("abcabc"),
            bin("(abc)(?1)"),
            list(vec![cap(atom("all"), "index")]),
        ),
        "{match,[{0,6},{0,3}]}",
    );
    // (?(DEFINE)...) subpattern + named subroutine call (?&y).
    check(
        &t,
        "define",
        run(
            &t,
            bin("2024"),
            bin(r"(?(DEFINE)(?<y>[0-9]{4}))(?&y)"),
            list(vec![cap(atom("all"), "index")]),
        ),
        "{match,[{0,4}]}",
    );
    // replace using a recursion pattern.
    check(
        &t,
        "replaceR",
        replace(
            &t,
            bin("x(a(b)c)y"),
            bin(r"\((?:[^()]|(?R))*\)"),
            bin("<>"),
            list(vec![tup(vec![atom("return"), atom("binary")])]),
        ),
        "<<120,60,62,121>>",
    );
}

#[test]
fn dupnames_match_otp() {
    let t = BifTable::new();
    // Duplicate named groups: capture by name returns the participating one.
    check(
        &t,
        "dupnames_run",
        run(
            &t,
            bin("Z9"),
            bin("(?<d>[a-z])|(?<d>[0-9])"),
            list(vec![atom("dupnames"), cap(list(vec![atom("d")]), "binary")]),
        ),
        "{match,[<<57>>]}",
    );
    // dupnames compile succeeds ({ok, MP}).
    let compiled = call(
        &t,
        "re",
        "compile",
        2,
        &[bin("(?<d>a)(?<d>b)"), list(vec![atom("dupnames")])],
    );
    match compiled.view() {
        ReprView::Tuple(e) if e.len() == 2 => {
            assert!(
                matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                "dupnames compile: expected {{ok, MP}}, got {compiled:?}"
            );
            assert!(
                matches!(e[1].view(), ReprView::Tuple(mp) if mp.len() == 5),
                "dupnames compile: MP must be the re_pattern 5-tuple, got {compiled:?}"
            );
        }
        other => panic!("dupnames compile: expected {{ok, MP}}, got {other:?}"),
    }
}

#[test]
fn common_patterns_still_match_through_feature_build() {
    // These route to the UNCHANGED fancy-regex path even with the feature on;
    // this guards the engine routing (no accidental capture by the pcre2 tail).
    let t = BifTable::new();
    check(
        &t,
        "lookahead",
        run(
            &t,
            bin("foobar"),
            bin("foo(?=bar)"),
            list(vec![cap(atom("all"), "index")]),
        ),
        "{match,[{0,3}]}",
    );
    check(
        &t,
        "global_plus",
        run(
            &t,
            bin("hello"),
            bin("l+"),
            list(vec![atom("global"), cap(atom("all"), "index")]),
        ),
        "{match,[[{2,2}]]}",
    );
    check(
        &t,
        "named_group_binary",
        run(
            &t,
            bin("2026-07"),
            bin(r"(?<y>\d{4})-(?<m>\d{2})"),
            list(vec![cap(list(vec![atom("y"), atom("m")]), "binary")]),
        ),
        "{match,[<<50,48,50,54>>,<<48,55>>]}",
    );
}
