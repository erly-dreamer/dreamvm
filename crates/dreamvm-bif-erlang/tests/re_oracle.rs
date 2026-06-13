//! Differential oracle test for `re:run/3` in `dreamvm-bif-erlang`.
//!
//! Loads the committed oracle TOML from `tests/oracles/re_oracle.toml`,
//! iterates each entry, drives DREAM's `re:run/3` BIF via
//! `BifTable::dispatch`, and asserts the result Term matches the value C
//! BEAM's PCRE2 `re:run/3` produced on the same input.
//!
//! # Why this exists
//!
//! DREAM's `re:` module is backed by the pure-Rust `fancy-regex` crate
//! (see the `re: engine decision` note in
//! `docs/crates/dreamvm-bif-erlang.md`). The prior RE2-style `regex` engine
//! could not express lookahead, lookbehind, or backreferences -- patterns
//! using them returned `{error, _}`. This oracle pins the new engine's
//! behaviour to C BEAM's for exactly those constructs, per ADR 0008.
//!
//! # Provenance
//!
//! The expected values were probed directly against the mise.toml-pinned
//! OTP (29.0.1). The generator (transcribe + re-run to regenerate):
//!
//! ```erlang
//! -module(re_oracle_gen).
//! -export([main/0]).
//! fmt(nomatch) -> "nomatch";
//! fmt(match) -> "match";
//! fmt({match, L}) -> io_lib:format("{match,~w}", [L]).
//! run(Name, Subj, Pat, Opts) ->
//!     io:format("~s => ~s~n", [Name, fmt(re:run(Subj, Pat, Opts))]).
//! main() ->
//!     run("lookahead_positive_match", "foobar", "foo(?=bar)", [{capture,all,index}]),
//!     %% ... (one line per oracle entry) ...
//!     ok.
//! ```
//!
//! Do not hand-edit the oracle values; if DREAM diverges, fix DREAM. See
//! ADR 0008.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::BifReturn;
use dreamvm_term::{ReprOwned, ReprView, Term};

// ---------------------------------------------------------------------------
// Oracle TOML types
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct ReOracleFile {
    provenance: Provenance,
    entries: Vec<ReEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct Provenance {
    otp_version: String,
    #[allow(dead_code)]
    generated_at: String,
    #[allow(dead_code)]
    probe_command: String,
}

#[derive(Debug, serde::Deserialize)]
struct ReEntry {
    name: String,
    subject: String,
    pattern: String,
    /// "all" | "first" | a list of named-group strings.
    capture: Capture,
    /// "index" | "binary" | "list".
    capture_type: String,
    #[serde(default)]
    global: bool,
    expected: Expected,
}

#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
enum Capture {
    Keyword(String),
    Names(Vec<String>),
}

#[derive(Debug, serde::Deserialize)]
#[serde(tag = "kind")]
enum Expected {
    #[serde(rename = "nomatch")]
    Nomatch,
    #[serde(rename = "match_groups")]
    MatchGroups { groups: Vec<Span> },
    #[serde(rename = "match_binaries")]
    MatchBinaries { binaries: Vec<String> },
    #[serde(rename = "match_lists")]
    MatchLists { lists: Vec<String> },
    #[serde(rename = "match_global_index")]
    MatchGlobalIndex { matches: Vec<Vec<Span>> },
}

#[derive(Debug, serde::Deserialize)]
struct Span {
    start: i64,
    len: i64,
}

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"))
}

fn bin(s: &str) -> Term {
    Term::binary(s.as_bytes().to_vec())
}

fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term::cons(t, acc))
}

/// Build the `Options` list for `re:run/3` from an oracle entry.
fn build_options(entry: &ReEntry) -> Term {
    let mut opts: Vec<Term> = Vec::new();
    if entry.global {
        opts.push(atom("global"));
    }
    let spec = match &entry.capture {
        Capture::Keyword(k) => atom(k),
        Capture::Names(names) => list(names.iter().map(|n| atom(n)).collect()),
    };
    opts.push(Term::tuple(vec![
        atom("capture"),
        spec,
        atom(&entry.capture_type),
    ]));
    list(opts)
}

fn unwrap_bif_return(r: Result<BifReturn, dreamvm_error::Exception>) -> Term {
    match r {
        Ok(BifReturn::Term(t)) => t,
        Ok(other) => panic!("re:run/3 is synchronous; unexpected BifReturn: {other:?}"),
        Err(e) => panic!(
            "expected Ok but got exception: class={} reason={:?}",
            e.class.as_str(),
            e.value
        ),
    }
}

// ---------------------------------------------------------------------------
// Result-Term decoders (turn DREAM's output into comparable shapes)
// ---------------------------------------------------------------------------

fn is_atom(t: &Term, name: &str) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == name)
}

fn collect_list(t: &Term) -> Vec<Term> {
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
                "expected proper list, got {:?}",
                Term::from_repr_owned(other)
            ),
        }
    }
    out
}

/// Decode a `{Start, Length}` index tuple.
fn decode_span(t: &Term) -> (i64, i64) {
    match t.view() {
        ReprView::Tuple(es) if es.len() == 2 => {
            let s = match es[0].view() {
                ReprView::Int(n) => n,
                _ => panic!("span start not int: {:?}", es[0]),
            };
            let l = match es[1].view() {
                ReprView::Int(n) => n,
                _ => panic!("span len not int: {:?}", es[1]),
            };
            (s, l)
        }
        _ => panic!("expected {{Start,Length}} tuple, got {:?}", t),
    }
}

/// Decode a binary Term to a String (oracle binaries are UTF-8 text).
fn decode_binary(t: &Term) -> String {
    match t.view() {
        ReprView::Binary(b) => String::from_utf8(b.to_vec()).expect("utf8 binary"),
        _ => panic!("expected binary, got {:?}", t),
    }
}

/// Decode a charlist Term to a String.
fn decode_charlist(t: &Term) -> String {
    collect_list(t)
        .iter()
        .map(|c| match c.view() {
            ReprView::Int(n) => char::from_u32(n as u32).expect("codepoint"),
            _ => panic!("charlist element not int: {:?}", c),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The oracle test
// ---------------------------------------------------------------------------

fn load_oracle() -> ReOracleFile {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracles/re_oracle.toml");
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read oracle file {path}: {e}"));
    toml::from_str(&text).unwrap_or_else(|e| panic!("failed to parse oracle file {path}: {e}"))
}

#[test]
fn re_oracle_file_loads_cleanly() {
    let oracle = load_oracle();
    assert!(!oracle.entries.is_empty(), "oracle must have entries");
    assert_eq!(oracle.provenance.otp_version, "29.0.1");
}

#[test]
fn re_run_matches_c_beam_pcre2_oracle() {
    let oracle = load_oracle();
    let bif_table = BifTable::new();
    let run_ref = bif_table
        .lookup("re", "run", 3)
        .expect("re:run/3 must be in BifTable");

    for entry in &oracle.entries {
        let args = [
            bin(&entry.subject),
            bin(&entry.pattern),
            build_options(entry),
        ];
        let result = unwrap_bif_return(bif_table.dispatch(run_ref, &args));

        match &entry.expected {
            Expected::Nomatch => {
                assert!(
                    is_atom(&result, "nomatch"),
                    "entry {:?}: expected nomatch, got {:?}",
                    entry.name,
                    result
                );
            }
            Expected::MatchGroups { groups } => {
                let captures = unwrap_match(&entry.name, &result);
                let actual: Vec<(i64, i64)> =
                    collect_list(&captures).iter().map(decode_span).collect();
                let expected: Vec<(i64, i64)> = groups.iter().map(|s| (s.start, s.len)).collect();
                assert_eq!(
                    actual, expected,
                    "entry {:?}: index-group mismatch",
                    entry.name
                );
            }
            Expected::MatchBinaries { binaries } => {
                let captures = unwrap_match(&entry.name, &result);
                let actual: Vec<String> =
                    collect_list(&captures).iter().map(decode_binary).collect();
                assert_eq!(
                    &actual, binaries,
                    "entry {:?}: binary-capture mismatch",
                    entry.name
                );
            }
            Expected::MatchLists { lists } => {
                let captures = unwrap_match(&entry.name, &result);
                let actual: Vec<String> = collect_list(&captures)
                    .iter()
                    .map(decode_charlist)
                    .collect();
                assert_eq!(
                    &actual, lists,
                    "entry {:?}: list-capture mismatch",
                    entry.name
                );
            }
            Expected::MatchGlobalIndex { matches } => {
                let outer = unwrap_match(&entry.name, &result);
                let actual: Vec<Vec<(i64, i64)>> = collect_list(&outer)
                    .iter()
                    .map(|inner| collect_list(inner).iter().map(decode_span).collect())
                    .collect();
                let expected: Vec<Vec<(i64, i64)>> = matches
                    .iter()
                    .map(|grp| grp.iter().map(|s| (s.start, s.len)).collect())
                    .collect();
                assert_eq!(
                    actual, expected,
                    "entry {:?}: global index mismatch",
                    entry.name
                );
            }
        }
    }

    eprintln!(
        "re_run_matches_c_beam_pcre2_oracle: {} entries verified against OTP {}",
        oracle.entries.len(),
        oracle.provenance.otp_version
    );
}

/// Unwrap a `{match, Captures}` tuple to its `Captures` element, panicking
/// with the entry name on any other shape.
fn unwrap_match(name: &str, result: &Term) -> Term {
    match result.view() {
        ReprView::Tuple(es) if es.len() == 2 && is_atom(&es[0], "match") => es[1].clone(),
        _ => panic!("entry {name:?}: expected {{match, _}}, got {result:?}"),
    }
}
