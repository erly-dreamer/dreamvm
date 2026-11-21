//! Owned Erlang term model for match specifications, with OTP's `%T` printer and
//! the term order the match-spec comparison BIFs use.
//!
//! A spec is read out of the process heap once ([`super::codec`]), linted and run
//! over this tree, and the result is written back. Terms with no structure a match
//! spec can look inside (pids, ports, references, funs, and bitstrings that are not
//! whole bytes) stay as heap words in [`Term::Opaque`].

use std::cmp::Ordering;
use std::rc::Rc;

use dreamvm_core_word::RawWord;
use num_bigint::BigInt;
use num_traits::{FromPrimitive, ToPrimitive};

/// What an [`Term::Opaque`] heap word is. The order is OTP's term order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum OpaqueKind {
    Ref,
    Fun,
    Port,
    Pid,
    /// Any other boxed term the match-spec machinery cannot look inside (a native record).
    Other,
}

/// A term the match-spec machinery only moves and compares.
#[derive(Clone, Debug)]
pub struct Opaque {
    pub kind: OpaqueKind,
    pub raw: RawWord,
    /// How `%T` prints it.
    pub text: Rc<str>,
}

/// An Erlang term, owned.
#[derive(Clone, Debug)]
pub enum Term {
    Nil,
    Atom(Rc<str>),
    Int(BigInt),
    Float(f64),
    /// A binary of whole bytes.
    Binary(Vec<u8>),
    /// A bitstring that is not a whole number of bytes: its bytes (the last one
    /// holding the trailing bits at its top) and its length in bits.
    Bits(Vec<u8>, u64),
    Tuple(Vec<Term>),
    /// A non-empty list: its elements and whatever follows them (never another
    /// `List`; `Nil` for a proper list).
    List(Vec<Term>, Box<Term>),
    /// Key/value pairs in the runtime's map order.
    Map(Vec<(Term, Term)>),
    Opaque(Opaque),
}

/// Largest map OTP keeps as a flatmap (`MAP_SMALL_MAP_LIMIT`); bigger ones are hash tries.
pub const FLATMAP_LIMIT: usize = 32;

impl Term {
    #[must_use]
    pub fn atom(name: &str) -> Self {
        Term::Atom(Rc::from(name))
    }

    #[must_use]
    pub fn small(n: i64) -> Self {
        Term::Int(BigInt::from(n))
    }

    #[must_use]
    pub fn boolean(b: bool) -> Self {
        Term::atom(if b { "true" } else { "false" })
    }

    /// A list of `items` ending in `tail`, flattened so that `tail` is never a list.
    #[must_use]
    pub fn list(mut items: Vec<Term>, tail: Term) -> Self {
        match tail {
            Term::List(more, end) => {
                items.extend(more);
                Self::list(items, *end)
            }
            tail if items.is_empty() => tail,
            tail => Term::List(items, Box::new(tail)),
        }
    }

    #[must_use]
    pub fn proper_list(items: Vec<Term>) -> Self {
        Self::list(items, Term::Nil)
    }

    #[must_use]
    pub fn is_atom(&self, name: &str) -> bool {
        matches!(self, Term::Atom(a) if &**a == name)
    }

    #[must_use]
    pub fn as_atom(&self) -> Option<&str> {
        match self {
            Term::Atom(a) => Some(a),
            _ => None,
        }
    }

    /// `is_list/1` in C terms: a cons cell. `[]` is not a "list" there.
    #[must_use]
    pub fn is_cons(&self) -> bool {
        matches!(self, Term::List(..))
    }

    #[must_use]
    pub fn as_tuple(&self) -> Option<&[Term]> {
        match self {
            Term::Tuple(t) => Some(t),
            _ => None,
        }
    }

    /// The proper-list elements, or `None` for anything else (including `[]`'s
    /// improper cousins).
    #[must_use]
    pub fn proper_items(&self) -> Option<&[Term]> {
        match self {
            Term::Nil => Some(&[]),
            Term::List(items, tail) if matches!(**tail, Term::Nil) => Some(items),
            _ => None,
        }
    }

    /// The `$N` variable number `db_is_variable` reads from an atom, or `None`.
    /// C accumulates it in an `int`, so a long digit string wraps.
    #[must_use]
    pub fn variable(&self) -> Option<u32> {
        variable_number(self.as_atom()?)
    }

    fn rank(&self) -> u8 {
        match self {
            Term::Int(_) | Term::Float(_) => 0,
            Term::Atom(_) => 1,
            Term::Opaque(Opaque {
                kind: OpaqueKind::Ref,
                ..
            }) => 2,
            Term::Opaque(Opaque {
                kind: OpaqueKind::Fun,
                ..
            }) => 3,
            Term::Opaque(Opaque {
                kind: OpaqueKind::Port,
                ..
            }) => 4,
            Term::Opaque(Opaque {
                kind: OpaqueKind::Pid,
                ..
            }) => 5,
            Term::Tuple(_) => 6,
            Term::Map(_) => 7,
            Term::Nil => 8,
            Term::List(..) => 9,
            Term::Opaque(Opaque {
                kind: OpaqueKind::Other,
                ..
            }) => 11,
            Term::Binary(_) | Term::Bits(..) => 10,
        }
    }
}

/// `db_is_variable`: `$` followed by `0`, or by a number with no leading zero.
/// The value is accumulated in a C `int`, so it wraps and can come out negative,
/// which is "not a variable".
#[must_use]
pub fn variable_number(name: &str) -> Option<u32> {
    let digits = name.strip_prefix('$')?;
    let bytes = digits.as_bytes();
    let first = *bytes.first()?;
    if first == b'0' {
        return (bytes.len() == 1).then_some(0);
    }
    if !first.is_ascii_digit() {
        return None;
    }
    let mut n: i32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        n = n.wrapping_mul(10).wrapping_add(i32::from(b - b'0'));
    }
    u32::try_from(n).ok()
}

/// Source of the order between two opaque heap words of the same kind.
pub trait OpaqueOrder {
    fn compare(&self, a: &Opaque, b: &Opaque, exact: bool) -> Ordering;
}

/// Compares `a` and `b` in OTP's term order. `exact` is `=:=`/`=/=` coercion
/// (`1` and `1.0` differ); otherwise it is `==`/`<` (they are equal).
#[must_use]
pub fn compare(a: &Term, b: &Term, exact: bool, opaque: &dyn OpaqueOrder) -> Ordering {
    match (a, b) {
        (Term::Int(x), Term::Int(y)) => x.cmp(y),
        (Term::Float(x), Term::Float(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (Term::Int(x), Term::Float(y)) => {
            let ord = compare_int_float(x, *y);
            if exact && ord == Ordering::Equal {
                // `1 =:= 1.0` is false; the integer sorts first.
                Ordering::Less
            } else {
                ord
            }
        }
        (Term::Float(_), Term::Int(_)) => compare(b, a, exact, opaque).reverse(),
        (Term::Atom(x), Term::Atom(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Term::Nil, Term::Nil) => Ordering::Equal,
        (Term::Tuple(x), Term::Tuple(y)) => x.len().cmp(&y.len()).then_with(|| {
            x.iter()
                .zip(y)
                .map(|(p, q)| compare(p, q, exact, opaque))
                .find(|o| *o != Ordering::Equal)
                .unwrap_or(Ordering::Equal)
        }),
        (Term::List(x, xt), Term::List(y, yt)) => {
            for (p, q) in x.iter().zip(y) {
                let ord = compare(p, q, exact, opaque);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            match x.len().cmp(&y.len()) {
                Ordering::Equal => compare(xt, yt, exact, opaque),
                Ordering::Less => compare(
                    xt,
                    &Term::List(y[x.len()..].to_vec(), yt.clone()),
                    exact,
                    opaque,
                ),
                Ordering::Greater => compare(
                    &Term::List(x[y.len()..].to_vec(), xt.clone()),
                    yt,
                    exact,
                    opaque,
                ),
            }
        }
        (Term::Map(x), Term::Map(y)) => compare_maps(x, y, exact, opaque),
        (Term::Binary(_) | Term::Bits(..), Term::Binary(_) | Term::Bits(..)) => {
            compare_bits(&bit_view(a), &bit_view(b))
        }
        (Term::Opaque(x), Term::Opaque(y)) if x.kind == y.kind => opaque.compare(x, y, exact),
        _ => a.rank().cmp(&b.rank()),
    }
}

/// A bitstring as its bytes with the unused bits of the last byte cleared, and its bit length.
fn bit_view(t: &Term) -> (Vec<u8>, u64) {
    match t {
        Term::Binary(b) => (b.clone(), b.len() as u64 * 8),
        Term::Bits(b, bits) => {
            let mut bytes = b.clone();
            if let (Some(last), rem @ 1..=7) = (bytes.last_mut(), bits % 8) {
                *last &= 0xFF << (8 - rem);
            }
            (bytes, *bits)
        }
        _ => (Vec::new(), 0),
    }
}

/// Bitstrings order bit by bit, then by length.
fn compare_bits(a: &(Vec<u8>, u64), b: &(Vec<u8>, u64)) -> Ordering {
    a.0.cmp(&b.0).then(a.1.cmp(&b.1))
}

/// OTP orders maps by size, then by their keys in key order, then by their values.
fn compare_maps(
    x: &[(Term, Term)],
    y: &[(Term, Term)],
    exact: bool,
    opaque: &dyn OpaqueOrder,
) -> Ordering {
    if x.len() != y.len() {
        return x.len().cmp(&y.len());
    }
    fn sorted<'m>(m: &'m [(Term, Term)], opaque: &dyn OpaqueOrder) -> Vec<&'m (Term, Term)> {
        let mut pairs: Vec<&(Term, Term)> = m.iter().collect();
        pairs.sort_by(|p, q| compare(&p.0, &q.0, true, opaque));
        pairs
    }
    let (x, y) = (sorted(x, opaque), sorted(y, opaque));
    for (p, q) in x.iter().zip(&y) {
        let ord = compare(&p.0, &q.0, true, opaque);
        if ord != Ordering::Equal {
            return ord;
        }
    }
    for (p, q) in x.iter().zip(&y) {
        let ord = compare(&p.1, &q.1, exact, opaque);
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

/// Exact comparison of an integer with a finite float.
fn compare_int_float(i: &BigInt, f: f64) -> Ordering {
    let whole = f.trunc();
    let Some(whole_int) = BigInt::from_f64(whole) else {
        // Not finite: every integer is smaller than +inf and larger than -inf.
        return if f > 0.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    };
    match i.cmp(&whole_int) {
        Ordering::Equal => {
            let fraction = f - whole;
            if fraction > 0.0 {
                Ordering::Less
            } else if fraction < 0.0 {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
        other => other,
    }
}

/// `a =:= b`.
#[must_use]
pub fn eq_exact(a: &Term, b: &Term, opaque: &dyn OpaqueOrder) -> bool {
    compare(a, b, true, opaque) == Ordering::Equal
}

/// Whether `n` is an Erlang small integer in OTP (60-bit) terms.
#[must_use]
pub fn is_otp_small(n: &BigInt) -> bool {
    n.to_i64()
        .is_some_and(|v| (-(1_i64 << 59)..(1_i64 << 59)).contains(&v))
}

// ----------------------------------------------------------------------------
// `%T` printing (`erl_printf_term.c`)
// ----------------------------------------------------------------------------

/// Renders `term` as `erts_printf("%T")` does, stopping once `limit` bytes exist.
#[must_use]
pub fn print_limited(term: &Term, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    print_into(term, &mut out, limit);
    out.truncate(limit);
    out
}

fn is_lower(c: u32) -> bool {
    (u32::from(b'a')..=u32::from(b'z')).contains(&c) || ((223..=255).contains(&c) && c != 247)
}

fn is_alnum(c: u32) -> bool {
    (u32::from(b'0')..=u32::from(b'9')).contains(&c)
        || is_lower(c)
        || (u32::from(b'A')..=u32::from(b'Z')).contains(&c)
        || ((192..=222).contains(&c) && c != 215)
}

fn print_atom(name: &str, out: &mut Vec<u8>) {
    if name.is_empty() {
        out.extend_from_slice(b"''");
        return;
    }
    let mut chars = name.chars().map(u32::from);
    let first = chars.next().unwrap_or(0);
    let need_quote = !is_lower(first) || chars.any(|c| !is_alnum(c) && c != u32::from(b'_'));
    if need_quote {
        out.push(b'\'');
    }
    for ch in name.chars() {
        match ch {
            '\'' => out.extend_from_slice(b"\\'"),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\u{b}' => out.extend_from_slice(b"\\v"),
            c if (c as u32) < 32 || (128..=159).contains(&(c as u32)) => {
                out.extend_from_slice(format!("\\{:03o}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0_u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    if need_quote {
        out.push(b'\'');
    }
}

/// C's `%e` with precision 6.
fn print_float(f: f64, out: &mut Vec<u8>) {
    let text = format!("{f:.6e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let sign = if exponent < 0 { '-' } else { '+' };
    out.extend_from_slice(format!("{mantissa}e{sign}{:02}", exponent.abs()).as_bytes());
}

/// `is_printable_string`: a non-empty proper list of printable bytes.
fn printable_string(items: &[Term], tail: &Term) -> Option<Vec<u8>> {
    if !matches!(tail, Term::Nil) {
        return None;
    }
    items
        .iter()
        .map(|item| match item {
            Term::Int(n) => n.to_u8().filter(|&c| {
                let control = c < b' ' || c == 127 || (128..160).contains(&c);
                !control || matches!(c, b' ' | b'\n' | b'\t' | b'\r')
            }),
            _ => None,
        })
        .collect()
}

fn print_into(term: &Term, out: &mut Vec<u8>, limit: usize) {
    if out.len() > limit {
        return;
    }
    match term {
        Term::Nil => out.extend_from_slice(b"[]"),
        Term::Atom(name) => print_atom(name, out),
        Term::Int(n) => out.extend_from_slice(n.to_string().as_bytes()),
        Term::Float(f) => print_float(*f, out),
        Term::Binary(bytes) => {
            let printable = !bytes.is_empty() && bytes.iter().all(|&b| (b' '..127).contains(&b));
            if printable {
                out.extend_from_slice(b"<<\"");
                for &b in bytes {
                    if b == b'"' {
                        out.push(b'\\');
                    }
                    out.push(b);
                }
                out.extend_from_slice(b"\">>");
            } else {
                out.extend_from_slice(b"<<");
                for (i, b) in bytes.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    out.extend_from_slice(b.to_string().as_bytes());
                }
                out.extend_from_slice(b">>");
            }
        }
        Term::Bits(bytes, bits) => {
            let (bytes, bits) = (bit_view(&Term::Bits(bytes.clone(), *bits)).0, *bits);
            out.extend_from_slice(b"<<");
            let whole = (bits / 8) as usize;
            for (i, b) in bytes.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                if i < whole {
                    out.extend_from_slice(b.to_string().as_bytes());
                } else {
                    let rem = bits % 8;
                    out.extend_from_slice(format!("{}:{rem}", b >> (8 - rem)).as_bytes());
                }
            }
            out.extend_from_slice(b">>");
        }
        Term::Tuple(elems) => {
            out.push(b'{');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                print_into(e, out, limit);
                if out.len() > limit {
                    return;
                }
            }
            out.push(b'}');
        }
        Term::List(items, tail) => {
            if let Some(bytes) = printable_string(items, tail) {
                out.push(b'"');
                for b in bytes {
                    match b {
                        b'\n' => out.extend_from_slice(b"\\n"),
                        b'"' => out.extend_from_slice(b"\\\""),
                        b => out.push(b),
                    }
                }
                out.push(b'"');
                return;
            }
            out.push(b'[');
            for (i, e) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                print_into(e, out, limit);
                if out.len() > limit {
                    return;
                }
            }
            if !matches!(**tail, Term::Nil) {
                out.push(b'|');
                print_into(tail, out, limit);
            }
            out.push(b']');
        }
        Term::Map(pairs) => {
            out.extend_from_slice(b"#{");
            for (i, (k, v)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                print_into(k, out, limit);
                out.extend_from_slice(b"=>");
                print_into(v, out, limit);
                if out.len() > limit {
                    return;
                }
            }
            out.push(b'}');
        }
        Term::Opaque(o) => out.extend_from_slice(o.text.as_bytes()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoOpaque;
    impl OpaqueOrder for NoOpaque {
        fn compare(&self, _: &Opaque, _: &Opaque, _: bool) -> Ordering {
            Ordering::Equal
        }
    }

    fn show(t: &Term) -> String {
        String::from_utf8_lossy(&print_limited(t, 1000)).into_owned()
    }

    #[test]
    fn variable_atoms_follow_db_is_variable() {
        assert_eq!(variable_number("$0"), Some(0));
        assert_eq!(variable_number("$12"), Some(12));
        assert_eq!(variable_number("$025"), None);
        assert_eq!(variable_number("$"), None);
        assert_eq!(variable_number("$_"), None);
        assert_eq!(variable_number("$$"), None);
        assert_eq!(variable_number("$1a"), None);
        // `int` accumulation wraps: 2^32 reads as 0, 2^31 is negative.
        assert_eq!(variable_number("$4294967296"), Some(0));
        assert_eq!(variable_number("$2147483648"), None);
    }

    #[test]
    fn printing_matches_erts_printf() {
        assert_eq!(show(&Term::atom("abc")), "abc");
        assert_eq!(show(&Term::atom("Abc")), "'Abc'");
        assert_eq!(show(&Term::atom("a@b")), "'a@b'");
        assert_eq!(show(&Term::atom("$1")), "'$1'");
        assert_eq!(show(&Term::atom("")), "''");
        assert_eq!(show(&Term::Float(1.5)), "1.500000e+00");
        assert_eq!(show(&Term::Float(-2.5e-7)), "-2.500000e-07");
        assert_eq!(show(&Term::Binary(b"hi".to_vec())), "<<\"hi\">>");
        assert_eq!(show(&Term::Binary(vec![1, 2])), "<<1,2>>");
        assert_eq!(show(&Term::Binary(vec![])), "<<>>");
        let s = Term::proper_list(b"ab".iter().map(|&c| Term::small(i64::from(c))).collect());
        assert_eq!(show(&s), "\"ab\"");
        let l = Term::list(vec![Term::small(1), Term::small(2)], Term::atom("x"));
        assert_eq!(show(&l), "[1,2|x]");
        let t = Term::Tuple(vec![Term::atom("a"), Term::Tuple(vec![]), Term::Nil]);
        assert_eq!(show(&t), "{a,{},[]}");
        let m = Term::Map(vec![(Term::atom("k"), Term::small(1))]);
        assert_eq!(show(&m), "#{k=>1}");
    }

    #[test]
    fn order_is_otps() {
        let o = &NoOpaque;
        let ord = |a: &Term, b: &Term, exact| compare(a, b, exact, o);
        assert_eq!(
            ord(&Term::small(1), &Term::Float(1.0), false),
            Ordering::Equal
        );
        assert_eq!(
            ord(&Term::small(1), &Term::Float(1.0), true),
            Ordering::Less
        );
        assert_eq!(
            ord(&Term::small(2), &Term::Float(1.5), false),
            Ordering::Greater
        );
        assert_eq!(
            ord(&Term::small(9), &Term::atom("a"), false),
            Ordering::Less
        );
        assert_eq!(
            ord(&Term::atom("b"), &Term::Tuple(vec![]), false),
            Ordering::Less
        );
        assert_eq!(
            ord(&Term::Nil, &Term::proper_list(vec![Term::Nil]), false),
            Ordering::Less
        );
        assert_eq!(
            ord(
                &Term::Tuple(vec![Term::small(1)]),
                &Term::Tuple(vec![Term::small(1), Term::small(0)]),
                false
            ),
            Ordering::Less
        );
    }
}
