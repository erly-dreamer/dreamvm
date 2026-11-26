//! Parser for the `=atoms` section.

use std::borrow::Cow;
use std::str::FromStr;

use erly_symbols::Atom;

use crate::error::CrashDumpError;
use crate::types::{AtomTable, ParseWarning, WarningTag};

/// Atom count sanity cap: 10 million. Prevents accidental OOM on a
/// corrupted dump. This is a correctness bound, not a security limit.
const ATOM_COUNT_CAP: u32 = 10_000_000;

/// Parse atoms from the `=atoms` section body.
///
/// Atoms are one per line. OTP renders atoms that need quoting with
/// surrounding `'` delimiters and escapes their content with the grammar in
/// `erts/emulator/beam/erl_printf_term.c::print_atom_name`; this parser
/// recovers the original atom name before constructing [`Atom`].
///
/// The cap check on `declared_count` stays a hard error: an over-cap
/// value signals "this is not a crash dump" or an attacker-shaped
/// input rather than a routine truncation. Per-atom construction
/// failures are recorded as [`ParseWarning`]s and the bad atom is
/// skipped.
pub fn parse_atoms(
    body: &str,
    declared_count: u32,
    warnings: &mut Vec<ParseWarning>,
) -> Result<AtomTable, CrashDumpError> {
    if declared_count > ATOM_COUNT_CAP {
        return Err(CrashDumpError::SectionShape {
            tag: "atoms",
            line: 0,
            detail: format!(
                "declared atom_count {declared_count} exceeds sanity cap {ATOM_COUNT_CAP}"
            ),
        });
    }

    let mut atoms: Vec<Atom> = Vec::with_capacity(declared_count.min(65536) as usize);

    for (lineno, line) in body.lines().enumerate() {
        if line.starts_with('=') {
            break;
        }
        if line.is_empty() {
            continue;
        }
        match parse_display_atom(line) {
            Ok(atom) => atoms.push(atom),
            Err(detail) => warnings.push(ParseWarning {
                tag: WarningTag::Atoms,
                line: lineno as u32,
                detail,
            }),
        }
    }

    Ok(AtomTable { atoms })
}

/// Decode the atom syntax emitted by `print_atom_name` in OTP crash dumps.
///
/// Bare names borrow from the source. Quoted names decode into an owned
/// string because their delimiters and escapes are not part of the atom.
fn decode_atom_name(line: &str) -> Result<Cow<'_, str>, String> {
    if !line.starts_with('\'') {
        return Ok(Cow::Borrowed(line));
    }

    let Some(inner) = line.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) else {
        return Err("quoted atom is missing its closing single quote".to_string());
    };

    let mut decoded = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            if ch == '\'' {
                return Err("quoted atom contains an unescaped single quote".to_string());
            }
            decoded.push(ch);
            continue;
        }

        let Some(escape) = chars.next() else {
            return Err("quoted atom ends with an incomplete escape".to_string());
        };
        match escape {
            '\'' => decoded.push('\''),
            '\\' => decoded.push('\\'),
            'n' => decoded.push('\n'),
            'f' => decoded.push('\u{c}'),
            't' => decoded.push('\t'),
            'r' => decoded.push('\r'),
            'b' => decoded.push('\u{8}'),
            'v' => decoded.push('\u{b}'),
            first @ '0'..='7' => {
                let Some(second @ '0'..='7') = chars.next() else {
                    return Err("quoted atom has an incomplete octal escape".to_string());
                };
                let Some(third @ '0'..='7') = chars.next() else {
                    return Err("quoted atom has an incomplete octal escape".to_string());
                };
                let value = first.to_digit(8).expect("matched octal digit") * 64
                    + second.to_digit(8).expect("matched octal digit") * 8
                    + third.to_digit(8).expect("matched octal digit");
                let Some(codepoint) = char::from_u32(value).filter(|_| value <= u8::MAX as u32)
                else {
                    return Err(format!(
                        "quoted atom octal escape \\{first}{second}{third} exceeds one byte"
                    ));
                };
                decoded.push(codepoint);
            }
            other => {
                return Err(format!("quoted atom contains unsupported escape \\{other}"));
            }
        }
    }

    Ok(Cow::Owned(decoded))
}

pub(crate) fn parse_display_atom(text: &str) -> Result<Atom, String> {
    Atom::from_str(&decode_atom_name(text)?).map_err(|e| format!("atom construction failed: {e}"))
}

/// Read one display atom before a delimiter that can also occur inside quotes.
pub(crate) fn parse_display_atom_prefix<'a>(
    text: &'a str,
    delimiters: &[char],
) -> Option<(Atom, &'a str)> {
    let end = if let Some(quoted) = text.strip_prefix('\'') {
        let mut escaped = false;
        let index = quoted.bytes().position(|byte| {
            if escaped {
                escaped = false;
                false
            } else {
                escaped = byte == b'\\';
                byte == b'\''
            }
        })?;
        index + 2
    } else {
        text.find(delimiters).unwrap_or(text.len())
    };
    let (atom, rest) = text.split_at(end);
    if atom.is_empty() {
        return None;
    }
    Some((parse_display_atom(atom).ok()?, rest))
}
