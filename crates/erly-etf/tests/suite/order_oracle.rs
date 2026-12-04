// Differential oracle test for `erly_etf::compare_terms`.
//
// For each entry in `tests/fixtures/etf_term_order_oracle.toml`:
//   1. Decode the `left` and `right` Erlang-source terms from their
//      committed ETF bytes... except the term-order oracle records the
//      SOURCE and the OTP-observed ordering, not the bytes. So instead
//      each entry carries the two term SOURCES plus OTP's standard-order
//      result (`lt` | `eq` | `gt`). We reconstruct the equivalent
//      `Term` values in Rust (a small source->Term builder covering the
//      curated input grammar) and assert `compare_terms` agrees with
//      OTP's ordering.
//
// The oracle was generated against OTP by the retired xtask selector
// `gen-etf-term-order-oracle`; see ADR 0008 for the oracle discipline. DO
// NOT hand-edit the oracle file. A missing fixture fails the test, since a
// skip would read as coverage.

use std::cmp::Ordering;
use std::path::Path;

use erly_etf::{EtfFloat, Term, compare_terms};
use erly_symbols::Atom;

const FIXTURE_REL: &str = "tests/fixtures/etf_term_order_oracle.toml";

#[derive(Debug)]
struct OracleEntry {
    description: String,
    left: String,
    right: String,
    ordering: String,
}

fn parse_oracle(text: &str) -> Vec<OracleEntry> {
    let mut entries = Vec::new();
    let mut description = None;
    let mut left = None;
    let mut right = None;
    let mut ordering = None;

    let flush = |entries: &mut Vec<OracleEntry>,
                 d: &mut Option<String>,
                 l: &mut Option<String>,
                 r: &mut Option<String>,
                 o: &mut Option<String>| {
        match (d.take(), l.take(), r.take(), o.take()) {
            (Some(d), Some(l), Some(r), Some(o)) => entries.push(OracleEntry {
                description: d,
                left: l,
                right: r,
                ordering: o,
            }),
            // A partially-filled row would silently shrink the corpus;
            // the committed fixture must parse completely.
            (None, None, None, None) => {}
            _ => panic!("incomplete [[entry]] row in the term-order oracle"),
        }
    };

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[entry]]" {
            flush(
                &mut entries,
                &mut description,
                &mut left,
                &mut right,
                &mut ordering,
            );
            continue;
        }
        if let Some(rest) = line.strip_prefix("description = ") {
            description = Some(toml_string_value(rest));
        } else if let Some(rest) = line.strip_prefix("left = ") {
            left = Some(toml_string_value(rest));
        } else if let Some(rest) = line.strip_prefix("right = ") {
            right = Some(toml_string_value(rest));
        } else if let Some(rest) = line.strip_prefix("ordering = ") {
            ordering = Some(toml_string_value(rest));
        }
    }
    flush(
        &mut entries,
        &mut description,
        &mut left,
        &mut right,
        &mut ordering,
    );
    entries
}

/// Extract the bare string value from a TOML `"..."` literal, handling
/// the escape sequences that appear in the curated inputs.
fn toml_string_value(s: &str) -> String {
    let s = s.trim();
    let inner = s
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// A small Erlang-source -> Term builder covering exactly the curated
// input grammar (numbers, atoms, tuples, lists, maps, binaries /
// bitstrings). It is deliberately minimal -- it is NOT a general Erlang
// parser; it only needs to reconstruct the terms the oracle inputs use.
// If a future input uses grammar this does not cover, the parser errors
// loudly (the test fails) rather than silently mis-parsing.
// ---------------------------------------------------------------------------

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Parser {
            s: s.as_bytes(),
            i: 0,
        }
    }

    fn parse(mut self) -> Result<Term, String> {
        let t = self.term()?;
        self.ws();
        if self.i != self.s.len() {
            return Err(format!(
                "trailing input at byte {}: {:?}",
                self.i,
                std::str::from_utf8(&self.s[self.i..]).unwrap_or("<utf8>")
            ));
        }
        Ok(t)
    }

    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, b: u8) -> Result<(), String> {
        self.ws();
        if self.s.get(self.i) == Some(&b) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("expected {:?} at byte {}", b as char, self.i))
        }
    }

    fn term(&mut self) -> Result<Term, String> {
        match self.peek() {
            Some(b'{') => self.tuple(),
            Some(b'[') => self.list(),
            Some(b'#') => self.map(),
            Some(b'<') => self.bitstring(),
            Some(b'\'') => self.quoted_atom(),
            Some(c) if c == b'-' || c.is_ascii_digit() => self.number(),
            Some(c) if c.is_ascii_lowercase() => self.bare_atom(),
            other => Err(format!("unexpected token {other:?} at byte {}", self.i)),
        }
    }

    fn number(&mut self) -> Result<Term, String> {
        self.ws();
        let start = self.i;
        if self.s.get(self.i) == Some(&b'-') {
            self.i += 1;
        }
        while self.i < self.s.len()
            && (self.s[self.i].is_ascii_digit()
                || matches!(self.s[self.i], b'.' | b'e' | b'E' | b'+' | b'-'))
        {
            // Stop `+`/`-` from swallowing a following term separator; only
            // accept them as exponent sign directly after e/E.
            if matches!(self.s[self.i], b'+' | b'-')
                && !matches!(self.s.get(self.i - 1), Some(b'e') | Some(b'E'))
            {
                break;
            }
            self.i += 1;
        }
        let text = std::str::from_utf8(&self.s[start..self.i]).map_err(|e| e.to_string())?;
        if text.contains('.') || text.contains('e') || text.contains('E') {
            let f: f64 = text.parse().map_err(|e| format!("float {text:?}: {e}"))?;
            Ok(Term::Float(
                EtfFloat::try_from(f).map_err(|e| e.to_string())?,
            ))
        } else {
            // Integer: pick the narrowest representation the encoder would.
            let big: i128 = text.parse().map_err(|e| format!("int {text:?}: {e}"))?;
            Ok(int_term(big, text))
        }
    }

    fn bare_atom(&mut self) -> Result<Term, String> {
        self.ws();
        let start = self.i;
        while self.i < self.s.len()
            && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_')
        {
            self.i += 1;
        }
        let name = std::str::from_utf8(&self.s[start..self.i]).map_err(|e| e.to_string())?;
        Ok(Term::Atom(
            Atom::from_utf8(name.as_bytes()).map_err(|e| format!("{e:?}"))?,
        ))
    }

    fn quoted_atom(&mut self) -> Result<Term, String> {
        self.eat(b'\'')?;
        let start = self.i;
        while self.i < self.s.len() && self.s[self.i] != b'\'' {
            self.i += 1;
        }
        let name = std::str::from_utf8(&self.s[start..self.i]).map_err(|e| e.to_string())?;
        // Escape sequences are outside the curated grammar: reject loudly
        // rather than silently mis-parsing the raw bytes as the name.
        if name.contains('\\') {
            return Err(format!("quoted-atom escapes are not supported: {name:?}"));
        }
        let name = name.to_string();
        self.eat(b'\'')?;
        Ok(Term::Atom(
            Atom::from_utf8(name.as_bytes()).map_err(|e| format!("{e:?}"))?,
        ))
    }

    fn tuple(&mut self) -> Result<Term, String> {
        self.eat(b'{')?;
        let elems = self.comma_terms(b'}')?;
        self.eat(b'}')?;
        Ok(Term::Tuple(elems))
    }

    fn list(&mut self) -> Result<Term, String> {
        self.eat(b'[')?;
        if self.peek() == Some(b']') {
            self.eat(b']')?;
            return Ok(Term::Nil);
        }
        let mut elems = Vec::new();
        let mut tail = Term::Nil;
        loop {
            elems.push(self.term()?);
            match self.peek() {
                Some(b',') => {
                    self.eat(b',')?;
                }
                Some(b'|') => {
                    self.eat(b'|')?;
                    tail = self.term()?;
                    break;
                }
                _ => break,
            }
        }
        self.eat(b']')?;
        Ok(Term::List {
            elements: elems,
            tail: Box::new(tail),
        })
    }

    fn map(&mut self) -> Result<Term, String> {
        self.eat(b'#')?;
        self.eat(b'{')?;
        let mut pairs = Vec::new();
        if self.peek() != Some(b'}') {
            loop {
                let k = self.term()?;
                self.eat(b'=')?;
                self.eat(b'>')?;
                let v = self.term()?;
                pairs.push((k, v));
                if self.peek() == Some(b',') {
                    self.eat(b',')?;
                } else {
                    break;
                }
            }
        }
        // OTP evaluates map associations through successive updates, so a
        // duplicate key in the source never yields a duplicate pair.
        // Duplicate associations are outside the curated grammar: reject
        // loudly rather than building a map value Erlang cannot produce.
        for i in 0..pairs.len() {
            for later in &pairs[i + 1..] {
                if compare_terms(&pairs[i].0, &later.0) == std::cmp::Ordering::Equal {
                    return Err(format!(
                        "duplicate map association is not supported: {:?}",
                        pairs[i].0
                    ));
                }
            }
        }
        self.eat(b'}')?;
        Ok(Term::Map(pairs))
    }

    /// Parse the curated `<<...>>` grammar: comma-separated segments,
    /// each either `Int` (a byte) or `Int:Size` (Size bits), or a
    /// string literal `"abc"`.
    fn bitstring(&mut self) -> Result<Term, String> {
        self.eat(b'<')?;
        self.eat(b'<')?;
        let mut bits: Vec<bool> = Vec::new();
        if self.peek() != Some(b'>') {
            loop {
                if self.peek() == Some(b'"') {
                    self.eat(b'"')?;
                    let start = self.i;
                    while self.i < self.s.len() && self.s[self.i] != b'"' {
                        self.i += 1;
                    }
                    let text =
                        std::str::from_utf8(&self.s[start..self.i]).map_err(|e| e.to_string())?;
                    // Erlang string escapes are outside the curated
                    // grammar: reject loudly rather than copying the raw
                    // bytes as segment values.
                    if text.contains('\\') {
                        return Err(format!(
                            "string-segment escapes are not supported: {text:?}"
                        ));
                    }
                    for byte in text.bytes() {
                        push_bits(&mut bits, byte as u128, 8);
                    }
                    self.eat(b'"')?;
                } else {
                    let val = self.uint()?;
                    let size = if self.peek() == Some(b':') {
                        self.eat(b':')?;
                        u32::try_from(self.uint()?)
                            .map_err(|e| format!("segment size out of u32 range: {e}"))?
                    } else {
                        8
                    };
                    push_bits(&mut bits, val, size);
                }
                if self.peek() == Some(b',') {
                    self.eat(b',')?;
                } else {
                    break;
                }
            }
        }
        self.eat(b'>')?;
        self.eat(b'>')?;
        Ok(bits_to_term(&bits))
    }

    fn uint(&mut self) -> Result<u128, String> {
        self.ws();
        let start = self.i;
        while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .map_err(|e| e.to_string())?
            .parse()
            .map_err(|e| format!("uint at byte {start}: {e}"))
    }

    fn comma_terms(&mut self, close: u8) -> Result<Vec<Term>, String> {
        let mut out = Vec::new();
        if self.peek() == Some(close) {
            return Ok(out);
        }
        loop {
            out.push(self.term()?);
            if self.peek() == Some(b',') {
                self.eat(b',')?;
            } else {
                break;
            }
        }
        Ok(out)
    }
}

/// Build the integer `Term` variant the ETF encoder would pick for a
/// value; `text` is used for magnitudes beyond `i128`.
fn int_term(v: i128, text: &str) -> Term {
    if (0..=255).contains(&v) {
        Term::SmallInteger(v as u8)
    } else if (i32::MIN as i128..=i32::MAX as i128).contains(&v) {
        Term::Integer(v as i32)
    } else {
        big_term(text)
    }
}

/// Parse a (possibly very large) decimal integer literal into a
/// `Term::BigInt` with little-endian base-256 digits.
fn big_term(text: &str) -> Term {
    use erly_etf::{BigInt, Sign};
    let (neg, digits_str) = if let Some(rest) = text.strip_prefix('-') {
        (true, rest)
    } else {
        (false, text)
    };
    // Repeated division by 256 over the decimal string.
    let mut decimal: Vec<u8> = digits_str.bytes().map(|b| b - b'0').collect();
    let mut out = Vec::new();
    while !(decimal.is_empty() || (decimal.len() == 1 && decimal[0] == 0)) {
        let mut rem = 0u32;
        let mut next = Vec::new();
        for &d in &decimal {
            let cur = rem * 10 + d as u32;
            let q = cur / 256;
            rem = cur % 256;
            if !(next.is_empty() && q == 0) {
                next.push(q as u8);
            }
        }
        out.push(rem as u8);
        decimal = if next.is_empty() { vec![0] } else { next };
    }
    if out.is_empty() {
        out.push(0);
    }
    Term::BigInt(BigInt {
        sign: if neg { Sign::Negative } else { Sign::Positive },
        digits: out,
    })
}

fn push_bits(bits: &mut Vec<bool>, value: u128, size: u32) {
    for k in (0..size).rev() {
        bits.push((value >> k) & 1 == 1);
    }
}

/// Pack a bit vector (MSB-first) into a `Term::Binary` if byte-aligned,
/// else a `Term::BitBinary`.
fn bits_to_term(bits: &[bool]) -> Term {
    use erly_etf::BitBinary;
    let mut bytes = vec![0u8; bits.len().div_ceil(8)];
    for (i, &bit) in bits.iter().enumerate() {
        if bit {
            bytes[i / 8] |= 1 << (7 - (i % 8));
        }
    }
    if bits.len().is_multiple_of(8) {
        Term::Binary(bytes)
    } else {
        let bits_in_last = (bits.len() % 8) as u8;
        Term::BitBinary(BitBinary::new(bytes, bits_in_last).expect("valid bitstring"))
    }
}

fn build(source: &str) -> Term {
    Parser::new(source)
        .parse()
        .unwrap_or_else(|e| panic!("failed to build term from {source:?}: {e}"))
}

// ---------------------------------------------------------------------------
// The actual test
// ---------------------------------------------------------------------------

#[test]
fn term_order_matches_oracle() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_REL);
    let text = std::fs::read_to_string(&fixture).unwrap_or_else(|e| {
        panic!(
            "cannot read the committed oracle {}: {e}; restore it from repository history",
            fixture.display()
        )
    });

    let entries = parse_oracle(&text);
    assert!(
        !entries.is_empty(),
        "oracle fixture parsed to zero entries -- check the file at {}",
        fixture.display()
    );

    let mut failures = 0usize;
    for entry in &entries {
        use std::cmp::Ordering;
        let expected = match entry.ordering.as_str() {
            "lt" => Ordering::Less,
            "eq" => Ordering::Equal,
            "gt" => Ordering::Greater,
            other => {
                eprintln!("FAIL [{}]: bad ordering {other:?}", entry.description);
                failures += 1;
                continue;
            }
        };
        let left = build(&entry.left);
        let right = build(&entry.right);
        let got = compare_terms(&left, &right);
        if got != expected {
            eprintln!(
                "FAIL [{}]: compare_terms({}, {}) = {got:?}, oracle says {expected:?}",
                entry.description, entry.left, entry.right
            );
            failures += 1;
        }
        // Antisymmetry: swapping must reverse (or preserve Equal).
        let rev = compare_terms(&right, &left);
        if rev != got.reverse() {
            eprintln!(
                "FAIL [{}]: antisymmetry broken: fwd {got:?}, rev {rev:?}",
                entry.description
            );
            failures += 1;
        }
    }

    assert_eq!(
        failures, 0,
        "{failures} term-order oracle entries failed (see output above)"
    );
}

#[test]
fn exact_float_order_distinguishes_signed_zero_even_inside_map_keys() {
    let minus = Term::Float(EtfFloat::try_from(-0.0).unwrap());
    let plus = Term::Float(EtfFloat::try_from(0.0).unwrap());
    assert_eq!(compare_terms(&minus, &plus), Ordering::Equal);
    assert_eq!(erly_etf::compare_terms_exact(&minus, &plus), Ordering::Less);
    let minus_key = Term::Map(vec![(minus, Term::Nil)]);
    let plus_key = Term::Map(vec![(plus, Term::Nil)]);
    assert_eq!(compare_terms(&minus_key, &plus_key), Ordering::Less);
}

#[test]
fn reference_order_uses_significant_words_from_high_to_low() {
    let reference = |ids: &[u32]| {
        Term::Reference(erly_etf::Ref::new(Atom::known("nonode@nohost"), 42, ids).unwrap())
    };
    assert_eq!(
        compare_terms(&reference(&[1]), &reference(&[1, 0])),
        Ordering::Equal
    );
    assert_eq!(
        compare_terms(&reference(&[2, 0]), &reference(&[1, 1])),
        Ordering::Less
    );
}
