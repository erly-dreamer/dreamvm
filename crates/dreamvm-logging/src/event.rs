//! The in-memory log-event model and the `Term` -> event extraction.
//!
//! OTP's log event is a map `#{level := level(), msg := msg(), meta := map()}`
//! where `msg()` is one of:
//! - `{io:format(), [term()]}`, a format string plus args (the common case).
//! - `{report, report()}`, a structured report (map or proplist).
//! - `{string, unicode:chardata()}`, a pre-rendered string.
//!
//! OTP's `logger:log_allowed/3` constructs this shape; the message variants are
//! documented in the `t:msg/0` type.
//!
//! DREAM renders the message eagerly to a `String` at emit time (the
//! `tracing` bridge and the ring buffer both want text), preserving the
//! original OTP `level` atom name and a flattened view of the metadata map.

use dreamvm_etf::dream_to_etf_for_format;
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_io_lib::{PrintableRange, format_with_printable_range};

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
/// Handles the three OTP message shapes. `{Format, Args}` uses the same
/// `erly-io-lib` formatter as DREAM's `io:format` BIFs. Invalid format input is
/// kept readable instead of making the logging path fail.
///
/// Mirrors the `t:msg/0` type from OTP's `logger`.
pub fn render_msg(msg: &Term) -> String {
    match msg.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            // {report, Report} | {string, Chardata} | {Format, Args}
            if let ReprView::Atom(tag) = elems[0].view() {
                match tag.atom().as_str() {
                    "report" => return render_report(&elems[1]),
                    "string" => return render_chardata(&elems[1]),
                    _ => {}
                }
            }
            // {Format, Args}
            let fmt = render_chardata(&elems[0]);
            let args = &elems[1];
            render_format(&elems[0], args).unwrap_or_else(|| fallback_format(fmt, args))
        }
        // A bare report map (some call sites pass the report directly).
        ReprView::Map(_) | ReprView::HamtMap(_) => render_report(msg),
        // Anything else: render the term as-is.
        _ => render_chardata(msg),
    }
}

fn render_format(format: &Term, args: &Term) -> Option<String> {
    let format = format_string(format)?;
    let args = collect_format_args(args)?;
    let range = match dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.printable_range()
    }) {
        dreamvm_resources::vm_settings::PrintableRange::Latin1 => PrintableRange::Latin1,
        dreamvm_resources::vm_settings::PrintableRange::Unicode => PrintableRange::Unicode,
    };
    format_with_printable_range(&format, &args, range).ok()
}

fn format_string(format: &Term) -> Option<String> {
    match format.view() {
        ReprView::Binary(bytes) => Some(match std::str::from_utf8(bytes) {
            Ok(text) => text.to_owned(),
            Err(_) => bytes.iter().map(|byte| *byte as char).collect(),
        }),
        ReprView::Nil => Some(String::new()),
        ReprView::Cons(_, _) => char_code_list(format),
        _ => None,
    }
}

fn collect_format_args(args: &Term) -> Option<Vec<EtfTerm>> {
    let mut rendered = Vec::new();
    let mut current = args;
    loop {
        match current.view() {
            ReprView::Nil => return Some(rendered),
            ReprView::Cons(head, tail) => {
                rendered.push(dream_to_etf_for_format(head));
                current = tail;
            }
            _ => return None,
        }
    }
}

fn fallback_format(format: String, args: &Term) -> String {
    if matches!(args.view(), ReprView::Nil) {
        format
    } else {
        format!("{format} {args}")
    }
}

/// Render an OTP `report()` (map or `[{Key, Val}]` proplist) to text.
///
/// Follows the shape of `logger:format_report/1`: a proplist of `{Tag, Data}`
/// pairs renders one `Tag: Data` per line; a bare list of terms renders one
/// term per line; a map renders its pairs. The exact column alignment OTP's
/// `format_term_list/3` produces (`    ~tp: ~tp`) is not reproduced verbatim;
/// the goal here is a readable, stable rendering for the ring buffer and the
/// `tracing` event. OTP's configured handler remains responsible for its own
/// final report framing.
pub fn render_report(report: &Term) -> String {
    match report.view() {
        ReprView::Map(sm) => sm
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(", "),
        ReprView::HamtMap(hamt) => {
            let mut pairs: Vec<_> = hamt.iter().collect();
            pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            pairs
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(", ")
        }
        ReprView::Cons(_, _) | ReprView::Nil => {
            let mut out = Vec::new();
            for item in iter_list(report) {
                match item.view() {
                    ReprView::Tuple(kv) if kv.len() == 2 => {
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
    match t.view() {
        ReprView::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Nil => String::new(),
        // A char-code list renders as its code points; fall back to the
        // term Display if it is not a printable list.
        ReprView::Cons(_, _) => char_code_list(t).unwrap_or_else(|| format!("{t}")),
        _ => format!("{t}"),
    }
}

/// Try to interpret a proper list of small non-negative integers as a string
/// of Unicode code points. Returns `None` if the list is improper or contains
/// a non-codepoint element (in which case the caller renders the term raw).
fn char_code_list(t: &Term) -> Option<String> {
    let mut s = String::new();
    let mut current = t;
    loop {
        match current.view() {
            ReprView::Nil => return Some(s),
            ReprView::Cons(head, tail) => {
                match head.view() {
                    ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => {
                        s.push(char::from_u32(n as u32)?);
                    }
                    _ => return None,
                }
                current = tail;
            }
            _ => return None,
        }
    }
}

/// Render an OTP logger metadata value.
///
/// `logger_formatter:to_string/2` emits printable Latin-1 lists as their text
/// while retaining term formatting for other values. This differs from
/// message chardata: an empty or non-printable list must remain `[]` or its
/// integer-list representation rather than becoming raw text.
fn render_meta_value(t: &Term) -> String {
    printable_latin1_char_code_list(t).unwrap_or_else(|| format!("{t}"))
}

fn printable_latin1_char_code_list(t: &Term) -> Option<String> {
    let mut s = String::new();
    let mut current = t;
    let mut saw_character = false;
    loop {
        match current.view() {
            ReprView::Nil => return saw_character.then_some(s),
            ReprView::Cons(head, tail) => {
                let ReprView::Int(codepoint) = head.view() else {
                    return None;
                };
                let codepoint = u32::try_from(codepoint).ok()?;
                if !matches!(codepoint, 0x20..=0x7E | 0xA0..=0xFF)
                    && !matches!(codepoint, 0x08..=0x0D | 0x1B)
                {
                    return None;
                }
                s.push(char::from_u32(codepoint)?);
                saw_character = true;
                current = tail;
            }
            _ => return None,
        }
    }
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
        match self.cur.view() {
            ReprView::Cons(cell_h, cell_t) => {
                self.cur = cell_t;
                Some(cell_h)
            }
            _ => None,
        }
    }
}

/// Flatten an OTP metadata map term to rendered `(key, value)` pairs.
///
/// The metadata is a map; DREAM renders each key and value to text. Non-map
/// metadata (which OTP would reject as `badarg` at the API boundary) yields an
/// empty vector here, because the BIF entry validates the shape before this is
/// reached.
pub fn flatten_meta(meta: &Term) -> Vec<(String, String)> {
    match meta.view() {
        ReprView::Map(sm) => sm
            .iter()
            .map(|(k, v)| (render_chardata(k), render_meta_value(v)))
            .collect(),
        ReprView::HamtMap(hamt) => {
            let mut pairs: Vec<_> = hamt.iter().collect();
            pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            pairs
                .iter()
                .map(|(k, v)| (render_chardata(k), render_meta_value(v)))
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
            t = Term::cons(it, t);
        }
        t
    }

    #[test]
    fn render_string_message() {
        // {string, <<"hello">>}
        let msg = Term::tuple(vec![atom("string"), binary("hello")]);
        assert_eq!(render_msg(&msg), "hello");
    }

    #[test]
    fn render_format_with_args() {
        // {<<"value=~p">>, [an_atom]}
        let msg = Term::tuple(vec![binary("value=~p"), list(vec![atom("an_atom")])]);
        assert_eq!(render_msg(&msg), "value=an_atom");
    }

    #[test]
    fn render_format_with_empty_args_is_just_the_format() {
        // {<<"plain">>, []}
        let msg = Term::tuple(vec![binary("plain"), Term::nil()]);
        assert_eq!(render_msg(&msg), "plain");
    }

    #[test]
    fn invalid_format_stays_readable() {
        let msg = Term::tuple(vec![binary("value=~p"), list(Vec::new())]);
        assert_eq!(render_msg(&msg), "value=~p");
    }

    #[test]
    fn improper_chardata_is_not_silently_truncated() {
        let improper = Term::cons(Term::int(104), atom("tail"));
        let msg = Term::tuple(vec![atom("string"), improper]);
        let rendered = render_msg(&msg);
        assert_ne!(rendered, "h");
        assert!(rendered.contains("tail"), "got {rendered:?}");
    }

    #[test]
    fn render_report_map() {
        // {report, #{what => crash, id => 7}}
        let report = Term::map_from_pairs(vec![
            (atom("id"), Term::int(7)),
            (atom("what"), atom("crash")),
        ]);
        let msg = Term::tuple(vec![atom("report"), report]);
        let s = render_msg(&msg);
        assert!(s.contains("id: 7"), "got {s:?}");
        assert!(s.contains("what: crash"), "got {s:?}");
    }

    #[test]
    fn render_report_proplist() {
        // {report, [{tag1, data1}, a_term]}
        let report = list(vec![
            Term::tuple(vec![atom("tag1"), atom("data1")]),
            atom("a_term"),
        ]);
        let msg = Term::tuple(vec![atom("report"), report]);
        let s = render_msg(&msg);
        assert!(s.contains("tag1: data1"), "got {s:?}");
        assert!(s.contains("a_term"), "got {s:?}");
    }

    #[test]
    fn char_code_list_renders_as_text() {
        // "hi" as a char-code list [104, 105]
        let msg = Term::tuple(vec![
            atom("string"),
            list(vec![Term::int(104), Term::int(105)]),
        ]);
        assert_eq!(render_msg(&msg), "hi");
    }

    #[test]
    fn flatten_meta_pairs() {
        let meta = Term::map_from_pairs(vec![
            (atom("mfa"), atom("foo")),
            (atom("line"), Term::int(10)),
            (
                atom("file"),
                list(
                    "src/foo.erl"
                        .bytes()
                        .map(|byte| Term::int(i64::from(byte)))
                        .collect(),
                ),
            ),
            (atom("nonprintable"), list(vec![Term::int(1), Term::int(2)])),
        ]);
        let flat = flatten_meta(&meta);
        assert!(flat.contains(&("mfa".to_string(), "foo".to_string())));
        assert!(flat.contains(&("line".to_string(), "10".to_string())));
        assert!(flat.contains(&("file".to_string(), "src/foo.erl".to_string())));
        assert!(flat.contains(&("nonprintable".to_string(), "[1,2]".to_string())));
    }
}
