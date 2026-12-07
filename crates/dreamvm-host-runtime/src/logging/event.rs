#![forbid(unsafe_code)]
//! Host rendering for detached OTP log events.
//!
//! The first-party BEAM handler serializes its allowed event once. Decoding
//! the portable tree here keeps host rendering independent of a process heap.
//! Terms render in `~tw` form, the unicode output encoding OTP's
//! `logger_formatter` uses, so a unicode atom prints as itself.

use erly_etf::Term as EtfTerm;
use erly_etf::io_lib::{PrintableRange, format, format_with_printable_range, write_unicode};

use crate::logging::level::Level;

/// A rendered log event held in the ring buffer and sent to tracing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEvent {
    /// OTP severity level.
    pub level: Level,
    /// Rendered message text.
    pub message: String,
    /// Flattened metadata key and value text.
    pub meta: Vec<(String, String)>,
}

impl LogEvent {
    /// Construct an event from already rendered parts.
    pub fn new(level: Level, message: impl Into<String>, meta: Vec<(String, String)>) -> Self {
        Self {
            level,
            message: message.into(),
            meta,
        }
    }
}

fn atom_name(value: &EtfTerm) -> Option<&str> {
    match value {
        EtfTerm::Atom(atom) => Some(atom.as_str()),
        _ => None,
    }
}

fn map_value<'a>(pairs: &'a [(EtfTerm, EtfTerm)], key: &str) -> Option<&'a EtfTerm> {
    pairs
        .iter()
        .find(|(candidate, _)| atom_name(candidate) == Some(key))
        .map(|(_, value)| value)
}

/// Interpret one decoded OTP `logger:log_event()` map.
pub fn from_etf_event(event: &EtfTerm) -> Option<LogEvent> {
    let EtfTerm::Map(pairs) = event else {
        return None;
    };
    let level = Level::from_atom_name(atom_name(map_value(pairs, "level")?)?)?;
    // `logger:log_event()` always carries all three keys; a map missing one is
    // not an event, so it is dropped rather than logged with an empty field.
    let message = render_msg(map_value(pairs, "msg")?);
    let meta = flatten_meta(map_value(pairs, "meta")?);
    Some(LogEvent::new(level, message, meta))
}

/// Render OTP's `{Format, Args}`, `{string, Chardata}`, or `{report, Report}`.
pub fn render_msg(msg: &EtfTerm) -> String {
    match msg {
        EtfTerm::Tuple(parts) if parts.len() == 2 => {
            match atom_name(&parts[0]) {
                Some("report") => return render_report(&parts[1]),
                Some("string") => return render_chardata(&parts[1]),
                _ => {}
            }
            render_format(&parts[0], &parts[1])
                .unwrap_or_else(|| fallback_format(render_chardata(&parts[0]), &parts[1]))
        }
        EtfTerm::Map(_) => render_report(msg),
        _ => render_chardata(msg),
    }
}

fn render_format(format: &EtfTerm, args: &EtfTerm) -> Option<String> {
    let format = format_string(format)?;
    let args = proper_list(args)?;
    let printable = match dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.printable_range()
    }) {
        dreamvm_resources::vm_settings::PrintableRange::Latin1 => PrintableRange::Latin1,
        dreamvm_resources::vm_settings::PrintableRange::Unicode => PrintableRange::Unicode,
    };
    format_with_printable_range(&format, args, printable).ok()
}

fn format_string(value: &EtfTerm) -> Option<String> {
    match value {
        // `io_lib_format:scan/2` runs `binary_to_list/1` on a binary format, so
        // every byte is one character, whether or not the bytes are valid UTF-8.
        EtfTerm::Binary(bytes) => Some(bytes.iter().map(|byte| char::from(*byte)).collect()),
        EtfTerm::Nil => Some(String::new()),
        EtfTerm::List { .. } => char_code_list(value),
        _ => None,
    }
}

fn proper_list(value: &EtfTerm) -> Option<&[EtfTerm]> {
    match value {
        EtfTerm::Nil => Some(&[]),
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => Some(elements),
        _ => None,
    }
}

fn fallback_format(format: String, args: &EtfTerm) -> String {
    if matches!(args, EtfTerm::Nil) {
        format
    } else {
        format!("{format} {}", write_unicode(args))
    }
}

/// Render a report map or list in stable host diagnostic form.
pub fn render_report(report: &EtfTerm) -> String {
    use std::fmt::Write as _;

    match report {
        EtfTerm::Map(pairs) => {
            let mut out = String::new();
            for (i, (key, value)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{}: {}", write_unicode(key), write_unicode(value));
            }
            out
        }
        // OTP's `logger:format_report/1` formats a report it cannot flatten,
        // such as an improper list, as the whole term.
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => {
            let mut out = String::new();
            for (i, item) in elements.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                match item {
                    EtfTerm::Tuple(parts) if parts.len() == 2 => {
                        let _ = write!(
                            out,
                            "{}: {}",
                            write_unicode(&parts[0]),
                            write_unicode(&parts[1])
                        );
                    }
                    _ => {
                        out.push_str(&write_unicode(item));
                    }
                }
            }
            out
        }
        EtfTerm::Nil => String::new(),
        _ => write_unicode(report),
    }
}

fn render_chardata(value: &EtfTerm) -> String {
    match value {
        EtfTerm::Atom(atom) => atom.as_str().to_owned(),
        EtfTerm::Nil => String::new(),
        // OTP's logger formats `{string, Chardata}` with `~ts`: nested lists,
        // UTF-8 binaries (each binary decoded on its own, falling back to one
        // character per byte), and a binary tail. Anything else renders as a
        // term.
        EtfTerm::Binary(_) | EtfTerm::List { .. } => {
            format("~ts", std::slice::from_ref(value)).unwrap_or_else(|_| write_unicode(value))
        }
        _ => write_unicode(value),
    }
}

fn char_code_list(value: &EtfTerm) -> Option<String> {
    let elements = proper_list(value)?;
    let mut text = String::new();
    for element in elements {
        let code = match element {
            EtfTerm::SmallInteger(value) => u32::from(*value),
            EtfTerm::Integer(value) => u32::try_from(*value).ok()?,
            _ => return None,
        };
        text.push(char::from_u32(code)?);
    }
    Some(text)
}

fn printable_latin1_list(value: &EtfTerm) -> Option<String> {
    let elements = proper_list(value)?;
    if elements.is_empty() {
        return None;
    }
    let mut text = String::new();
    for element in elements {
        let code = match element {
            EtfTerm::SmallInteger(value) => u32::from(*value),
            EtfTerm::Integer(value) => u32::try_from(*value).ok()?,
            _ => return None,
        };
        if !matches!(code, 0x20..=0x7e | 0xa0..=0xff | 0x08..=0x0d | 0x1b) {
            return None;
        }
        text.push(char::from_u32(code)?);
    }
    Some(text)
}

/// Flatten logger metadata for the host ring and tracing subscriber.
///
/// This is a diagnostic projection to text: each key and value is rendered
/// and its term category is not kept. OTP logger metadata keys are atoms, so a
/// binary key and an atom key with the same spelling project to the same key.
pub fn flatten_meta(meta: &EtfTerm) -> Vec<(String, String)> {
    let EtfTerm::Map(pairs) = meta else {
        return Vec::new();
    };
    pairs
        .iter()
        .map(|(key, value)| {
            let rendered = printable_latin1_list(value).unwrap_or_else(|| write_unicode(value));
            (render_chardata(key), rendered)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    #[test]
    fn etf_event_projects_level_message_and_meta() {
        let term = EtfTerm::Map(vec![
            (
                EtfTerm::Atom(Atom::known("level")),
                EtfTerm::Atom(Atom::known("error")),
            ),
            (
                EtfTerm::Atom(Atom::known("msg")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("string")),
                    EtfTerm::Binary(b"hello".to_vec()),
                ]),
            ),
            (
                EtfTerm::Atom(Atom::known("meta")),
                EtfTerm::Map(vec![(
                    EtfTerm::Atom(Atom::known("domain")),
                    list(chars("test"), EtfTerm::Nil),
                )]),
            ),
        ]);
        let event = from_etf_event(&term).expect("well-formed event");
        assert_eq!(event.level, Level::Error);
        assert_eq!(event.message, "hello");
        assert_eq!(event.meta, vec![("domain".to_owned(), "test".to_owned())]);
    }

    #[test]
    fn etf_event_missing_a_required_key_is_not_an_event() {
        let entry = |key: &str, value: EtfTerm| (EtfTerm::Atom(Atom::known(key)), value);
        let level = || entry("level", EtfTerm::Atom(Atom::known("info")));
        let msg = || entry("msg", EtfTerm::Binary(b"x".to_vec()));
        let meta = || entry("meta", EtfTerm::Map(Vec::new()));

        assert!(from_etf_event(&EtfTerm::Map(vec![level(), msg(), meta()])).is_some());
        assert!(from_etf_event(&EtfTerm::Map(vec![level(), meta()])).is_none());
        assert!(from_etf_event(&EtfTerm::Map(vec![level(), msg()])).is_none());
        assert!(from_etf_event(&EtfTerm::Map(vec![msg(), meta()])).is_none());
    }

    fn chars(text: &str) -> Vec<EtfTerm> {
        text.chars()
            .map(|c| match u8::try_from(u32::from(c)) {
                Ok(byte) => EtfTerm::SmallInteger(byte),
                Err(_) => EtfTerm::Integer(i32::try_from(u32::from(c)).unwrap()),
            })
            .collect()
    }

    fn list(elements: Vec<EtfTerm>, tail: EtfTerm) -> EtfTerm {
        EtfTerm::List {
            elements,
            tail: Box::new(tail),
        }
    }

    #[test]
    fn string_message_renders_nested_unicode_chardata_as_text() {
        // `logger:log(info, {string, ["ħello ", <<"wörld">>, [$!] | <<"?">>]})`
        // prints `ħello wörld!?` through OTP's `~ts` directive.
        let chardata = list(
            vec![
                list(chars("\u{127}ello "), EtfTerm::Nil),
                EtfTerm::Binary("w\u{f6}rld".as_bytes().to_vec()),
                list(chars("!"), EtfTerm::Nil),
            ],
            EtfTerm::Binary(b"?".to_vec()),
        );
        let msg = EtfTerm::Tuple(vec![EtfTerm::Atom(Atom::known("string")), chardata]);
        assert_eq!(render_msg(&msg), "\u{127}ello w\u{f6}rld!?");
    }

    #[test]
    fn binary_format_expands_each_byte_as_one_character() {
        // `logger:log(info, <<"caf\xc3\xa9 ~p">>, [x])` runs `binary_to_list/1`
        // over the format in `io_lib_format:scan/2`, so the UTF-8 bytes of an
        // accented letter print as two Latin-1 characters on the pinned OTP.
        let msg = EtfTerm::Tuple(vec![
            EtfTerm::Binary("caf\u{e9} ~p".as_bytes().to_vec()),
            list(vec![EtfTerm::Atom(Atom::known("x"))], EtfTerm::Nil),
        ]);
        assert_eq!(render_msg(&msg), "caf\u{c3}\u{a9} x");
        let invalid = EtfTerm::Tuple(vec![EtfTerm::Binary(vec![0xff, b'~', b'n']), EtfTerm::Nil]);
        assert_eq!(render_msg(&invalid), "\u{ff}\n");
    }

    #[test]
    fn string_message_decodes_each_binary_on_its_own() {
        // `~ts` decodes every binary separately, so a UTF-8 sequence split
        // across two binaries prints one character per byte, as on the
        // pinned OTP: `{string, [<<195>>, <<169>>]}` prints `Ã©`.
        let split = list(
            vec![EtfTerm::Binary(vec![195]), EtfTerm::Binary(vec![169])],
            EtfTerm::Nil,
        );
        let msg = EtfTerm::Tuple(vec![EtfTerm::Atom(Atom::known("string")), split]);
        assert_eq!(render_msg(&msg), "\u{c3}\u{a9}");
    }

    #[test]
    fn string_message_that_is_not_chardata_renders_as_a_term() {
        // A code point in tail position is not chardata.
        let improper = list(chars("ab"), EtfTerm::SmallInteger(b'c'));
        let msg = EtfTerm::Tuple(vec![EtfTerm::Atom(Atom::known("string")), improper]);
        assert_eq!(render_msg(&msg), "[97,98|99]");
    }

    #[test]
    fn improper_report_list_renders_as_the_whole_term() {
        let pair = EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("key")),
            EtfTerm::SmallInteger(1),
        ]);
        let report = list(vec![pair], EtfTerm::Atom(Atom::known("tail")));
        assert_eq!(render_report(&report), "[{key,1}|tail]");
    }

    #[test]
    fn report_renders_unicode_atoms_as_otp_logger_formatter() {
        // OTP's `logger_formatter` with `single_line => true` renders the
        // report `#{'ħa' => 'ħa'}` as `'ħa': 'ħa'` on the pinned OTP.
        let atom = EtfTerm::Atom(Atom::from_utf8("\u{127}a".as_bytes()).unwrap());
        let report = EtfTerm::Map(vec![(atom.clone(), atom)]);
        assert_eq!(render_report(&report), "'\u{127}a': '\u{127}a'");
    }

    #[test]
    fn a_large_report_keeps_the_unicode_encoding() {
        // Rendering past the formatter's output budget must not change the
        // encoding: the atom after a 4 MiB binary still prints as itself.
        let atom = EtfTerm::Atom(Atom::from_utf8("\u{127}".as_bytes()).unwrap());
        let value = EtfTerm::Tuple(vec![EtfTerm::Binary(vec![255; 4 << 20]), atom.clone()]);
        let rendered = render_report(&EtfTerm::Map(vec![(atom, value)]));
        assert!(
            rendered.starts_with("'\u{127}': {<<255,255,"),
            "{}",
            &rendered[..32]
        );
        assert!(
            rendered.ends_with(",255>>,'\u{127}'}"),
            "{}",
            &rendered[rendered.len() - 32..]
        );
    }
}
