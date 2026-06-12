//! The in-memory log-event model and the `Term` -> event extraction.
//!
//! OTP's log event is a map `#{level := level(), msg := msg(), meta := map()}`
//! where `msg()` is one of:
//! - `{io:format(), [term()]}` -- a format string plus args (the common case).
//! - `{report, report()}` -- a structured report (map or proplist).
//! - `{string, unicode:chardata()}` -- a pre-rendered string.
//!
//! OTP source: `lib/kernel/src/logger.erl` `log_allowed/3` constructs this
//! shape; the message variants are documented in the `t:msg/0` type.
//!
//! DREAM renders the message eagerly to a `String` at emit time (the
//! `tracing` bridge and the ring buffer both want text), preserving the
//! original OTP `level` atom name and a flattened view of the metadata map.

use dreamvm_term::{Repr, Term};

use crate::level::Level;

/// A rendered log event held in the ring buffer and handed to the tracing
/// bridge.
///
/// The message is already formatted to text; metadata is flattened to
/// `(key, value)` string pairs in the term-sorted order DREAM maps use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEvent {
    /// The OTP severity level.
    pub level: Level,
    /// The rendered message text.
    pub message: String,
    /// Flattened metadata key/value pairs (rendered to text).
    pub meta: Vec<(String, String)>,
}

impl LogEvent {
    /// Construct an event from already-rendered parts. Used by the
    /// `error_logger`/SASL report path and by tests.
    pub fn new(level: Level, message: impl Into<String>, meta: Vec<(String, String)>) -> Self {
        LogEvent {
            level,
            message: message.into(),
            meta,
        }
    }
}

/// Render an OTP `msg()` term to display text.
///
/// Handles the three OTP message shapes. For `{Format, Args}` DREAM does not
/// reimplement `io_lib:format` here (that lives in `dreamvm-bif-erlang`'s
/// `io_format` module and is not reachable from this layer); instead it renders
/// a faithful, debuggable approximation: the format string with the argument
/// list appended. This keeps the message human-readable in the ring buffer and
/// in `tracing` output without coupling the logging backend to the formatter.
///
/// OTP source: `logger.erl` `t:msg/0`.
pub fn render_msg(msg: &Term) -> String {
    match &msg.0 {
        Repr::Tuple(elems) if elems.len() == 2 => {
            // {report, Report} | {string, Chardata} | {Format, Args}
            if let Repr::Atom(tag) = &elems[0].0 {
                match tag.atom().as_str() {
                    "report" => return render_report(&elems[1]),
                    "string" => return render_chardata(&elems[1]),
                    _ => {}
                }
            }
            // {Format, Args}: render format string + args.
            let fmt = render_chardata(&elems[0]);
            let args = &elems[1];
            if matches!(args.0, Repr::Nil) {
                fmt
            } else {
                format!("{fmt} {args}")
            }
        }
        // A bare report map (some call sites pass the report directly).
        Repr::Map(_) | Repr::HamtMap(_) => render_report(msg),
        // Anything else: render the term as-is.
        _ => render_chardata(msg),
    }
}

/// Render an OTP `report()` (map or `[{Key, Val}]` proplist) to text.
///
/// Mirrors the shape of `logger:format_report/1`
/// (`logger.erl:671` `format_report/1`): a proplist of `{Tag, Data}` pairs
/// renders one `Tag: Data` per line; a bare list of terms renders one term per
/// line; a map renders its pairs. The exact column alignment OTP's
/// `format_term_list/3` produces (`    ~tp: ~tp`) is not reproduced verbatim;
/// the goal here is a readable, stable rendering for the ring buffer and the
/// `tracing` event, not byte-for-byte OTP `=ERROR REPORT=` framing (that lives
/// in the SASL formatter, `report.rs`).
pub fn render_report(report: &Term) -> String {
    match &report.0 {
        Repr::Map(sm) => sm
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(", "),
        Repr::HamtMap(hamt) => {
            let mut pairs: Vec<_> = hamt.iter().collect();
            pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            pairs
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(", ")
        }
        Repr::Cons(_) | Repr::Nil => {
            let mut out = Vec::new();
            for item in iter_list(report) {
                match &item.0 {
                    Repr::Tuple(kv) if kv.len() == 2 => {
                        out.push(format!("{}: {}", kv[0], kv[1]));
                    }
                    _ => out.push(format!("{item}")),
                }
            }
            out.join(", ")
        }
        _ => format!("{report}"),
    }
}

/// Render chardata (binary, char-code list, atom, or any term) to text.
fn render_chardata(t: &Term) -> String {
    match &t.0 {
        Repr::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        Repr::Atom(a) => a.atom().as_str().to_string(),
        Repr::Nil => String::new(),
        // A char-code list renders as its code points; fall back to the
        // term Display if it is not a printable list.
        Repr::Cons(_) => char_code_list(t).unwrap_or_else(|| format!("{t}")),
        _ => format!("{t}"),
    }
}

/// Try to interpret a proper list of small non-negative integers as a string
/// of Unicode code points. Returns `None` if the list is improper or contains
/// a non-codepoint element (in which case the caller renders the term raw).
fn char_code_list(t: &Term) -> Option<String> {
    let mut s = String::new();
    for item in iter_list(t) {
        match &item.0 {
            Repr::Int(n) if (0..=0x10FFFF).contains(n) => {
                s.push(char::from_u32(*n as u32)?);
            }
            _ => return None,
        }
    }
    Some(s)
}

/// Iterate the elements of a (possibly improper) Erlang list. Stops at the
/// first non-cons tail; an improper tail is not yielded.
fn iter_list(t: &Term) -> impl Iterator<Item = &Term> {
    ListIter { cur: t }
}

struct ListIter<'a> {
    cur: &'a Term,
}

impl<'a> Iterator for ListIter<'a> {
    type Item = &'a Term;

    fn next(&mut self) -> Option<&'a Term> {
        match &self.cur.0 {
            Repr::Cons(cell) => {
                self.cur = &cell.1;
                Some(&cell.0)
            }
            _ => None,
        }
    }
}

/// Flatten an OTP metadata map term to rendered `(key, value)` pairs.
///
/// The metadata is a map; DREAM renders each key and value to text. Non-map
/// metadata (which OTP would reject as `badarg` at the API boundary) yields an
/// empty vector here -- the BIF entry validates the shape before this is
/// reached.
pub fn flatten_meta(meta: &Term) -> Vec<(String, String)> {
    match &meta.0 {
        Repr::Map(sm) => sm
            .iter()
            .map(|(k, v)| (render_chardata(k), format!("{v}")))
            .collect(),
        Repr::HamtMap(hamt) => {
            let mut pairs: Vec<_> = hamt.iter().collect();
            pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            pairs
                .iter()
                .map(|(k, v)| (render_chardata(k), format!("{v}")))
                .collect()
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    fn atom(s: &str) -> Term {
        Term::atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn binary(s: &str) -> Term {
        Term::binary(s.as_bytes().to_vec())
    }

    fn list(items: Vec<Term>) -> Term {
        let mut t = Term::nil();
        for it in items.into_iter().rev() {
            t = Term(Repr::Cons(Box::new((it, t))));
        }
        t
    }

    #[test]
    fn render_string_message() {
        // {string, <<"hello">>}
        let msg = Term(Repr::Tuple(Box::new(vec![atom("string"), binary("hello")])));
        assert_eq!(render_msg(&msg), "hello");
    }

    #[test]
    fn render_format_with_args() {
        // {<<"value=~p">>, [an_atom]}
        // An atom arg renders unambiguously via Display (a small-int list
        // would render as its printable-codepoint string per OTP `~p`, which
        // is correct but not what this test is checking).
        let msg = Term(Repr::Tuple(Box::new(vec![
            binary("value=~p"),
            list(vec![atom("an_atom")]),
        ])));
        // The format string and the arg list are both present; the format
        // directives are not expanded at this layer.
        let s = render_msg(&msg);
        assert!(s.starts_with("value=~p"), "got {s:?}");
        assert!(s.contains("an_atom"), "got {s:?}");
    }

    #[test]
    fn render_format_with_empty_args_is_just_the_format() {
        // {<<"plain">>, []}
        let msg = Term(Repr::Tuple(Box::new(vec![binary("plain"), Term::nil()])));
        assert_eq!(render_msg(&msg), "plain");
    }

    #[test]
    fn render_report_map() {
        // {report, #{what => crash, id => 7}}
        let report = Term::map_from_pairs(vec![
            (atom("id"), Term::int(7)),
            (atom("what"), atom("crash")),
        ]);
        let msg = Term(Repr::Tuple(Box::new(vec![atom("report"), report])));
        let s = render_msg(&msg);
        assert!(s.contains("id: 7"), "got {s:?}");
        assert!(s.contains("what: crash"), "got {s:?}");
    }

    #[test]
    fn render_report_proplist() {
        // {report, [{tag1, data1}, a_term]}
        let report = list(vec![
            Term(Repr::Tuple(Box::new(vec![atom("tag1"), atom("data1")]))),
            atom("a_term"),
        ]);
        let msg = Term(Repr::Tuple(Box::new(vec![atom("report"), report])));
        let s = render_msg(&msg);
        assert!(s.contains("tag1: data1"), "got {s:?}");
        assert!(s.contains("a_term"), "got {s:?}");
    }

    #[test]
    fn char_code_list_renders_as_text() {
        // "hi" as a char-code list [104, 105]
        let msg = Term(Repr::Tuple(Box::new(vec![
            atom("string"),
            list(vec![Term::int(104), Term::int(105)]),
        ])));
        assert_eq!(render_msg(&msg), "hi");
    }

    #[test]
    fn flatten_meta_pairs() {
        let meta = Term::map_from_pairs(vec![
            (atom("mfa"), atom("foo")),
            (atom("line"), Term::int(10)),
        ]);
        let flat = flatten_meta(&meta);
        assert!(flat.contains(&("mfa".to_string(), "foo".to_string())));
        assert!(flat.contains(&("line".to_string(), "10".to_string())));
    }
}
