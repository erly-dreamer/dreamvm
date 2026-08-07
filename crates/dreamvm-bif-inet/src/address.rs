//! Pure IP-address string parsers: `inet:parse_ipv4_address/1`,
//! `parse_ipv4strict_address/1`, `parse_ipv6_address/1`,
//! `parse_ipv6strict_address/1`, `parse_address/1`, `parse_strict_address/1`,
//! and the inverse `inet:ntoa/1`.
//!
//! These are pure value transforms (no socket, no I/O); OTP implements them
//! in `inet_parse`. They are the classification primitives `uri_string`
//! (RFC 3986) uses to decide whether a host component is an IPv4
//! literal, an IPv6 literal, or a reg-name: `uri_string:validate_ipv4_address/1`
//! and `validate_ipv6_address/1` call the *strict* variants, and
//! `classify_host/1` routes `encode_host/1` through them.
//!
//! # Strict vs non-strict (OTP semantics, verified against OTP 29.0.5)
//!
//! - **strict** (`*strict_address`): canonical dotted-decimal / RFC 5952 only.
//!   Rejects leading zeros (`01.2.3.4`), short forms (`1.2.3`), out-of-range
//!   octets, and surrounding whitespace. Rust's `std::net::Ipv4Addr` /
//!   `Ipv6Addr` `FromStr` match this exactly (cross-checked case-by-case).
//! - **non-strict** (`parse_ipv4_address` / `parse_ipv6_address`): additionally
//!   accept the historical `inet_aton(3)` IPv4 forms `a.b.c`, `a.b` and `a`,
//!   where the trailing field expands to fill every octet the leading fields
//!   did not claim (`"10.12345"` -> `{10,0,48,57}`), and where each field's
//!   base follows C (`0x` hex, leading `0` octal, otherwise decimal). OTP:
//!   `inet_parse:ipv4_address/1` (`d8/d4/d2/d1` clauses). The non-strict IPv6
//!   parser has no abbreviation of its own but is not merely the strict one:
//!   `inet_parse:ipv6_address/1` tries the relaxed IPv4 grammar first and
//!   returns a v4-mapped address on a hit, so `"1.2.3.4"` parses as
//!   `{0,0,0,0,0,16#ffff,258,772}`, not `einval`.

use std::net::{Ipv4Addr, Ipv6Addr};

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use crate::atoms::{atom_einval, atom_error, atom_ok};

/// `{ok, Inner}`.
fn ok_tuple(inner: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_ok()), inner])
}

/// `{error, einval}`: the sole error every inet address parser returns.
fn einval() -> Term {
    Term::tuple(vec![Term::atom(atom_error()), Term::atom(atom_einval())])
}

/// `error:function_clause`: raised by the `inet_parse` address clauses on a
/// non-list (or improper-list) argument.
fn function_clause() -> Exception {
    Exception::function_clause_no_interner()
}

/// Classification of a parse-BIF argument by **term shape**, mirroring how OTP's
/// `inet_parse` reacts. OTP accepts only `string()` (a charlist) here; the
/// outcome for everything else is determined by the argument's shape, NOT by
/// whether it could decode to bytes, so a `binary` is rejected exactly like a
/// tuple/atom/integer (it is not a list). Verified against live OTP 29.0.5.
enum ArgShape {
    /// A proper charlist of byte-valued integers: the only accepted shape.
    /// Carries the decoded UTF-8 string to feed the address grammar.
    String(String),
    /// A proper list that is NOT a clean byte charlist (an empty list, or a
    /// list with an out-of-range / negative / non-integer element. OTP's parser
    /// runs over it, the grammar fails, the inner `erlang:error(badarg)` is
    /// caught by the `try ... catch error:badarg` wrapper -> `{error,einval}`
    /// for ALL six BIFs.
    ProperListFails,
    /// An improper list (`[H|T]` with a non-list, non-nil tail). OTP's
    /// list-recursive `_addr` clauses pattern-match the tail and raise
    /// `function_clause` (which the `error:badarg` catch does NOT swallow),
    /// EXCEPT `ipv6strict_address/1`, whose `ipv6_addr` split tolerates the
    /// improper tail and yields `{error,einval}`.
    Improper,
    /// Not a list at all -- a binary, tuple, atom, or integer. The `is_list/1`
    /// guard on the `inet_parse` entry clause fails. The catch-all variants
    /// (`strict_address/1`, `address/1`, `ipv6strict_address/1`) have an
    /// `f(_) -> {error,einval}` clause; the bare variants (`ipv4_address/1`,
    /// `ipv6_address/1`, `ipv4strict_address/1`) have none and raise
    /// `function_clause`.
    NonList,
}

/// Classify a parse-BIF argument by shape (see `ArgShape`). Walks the list to
/// distinguish a clean byte charlist from an improper list or a proper list
/// with a bad element: the three list shapes OTP treats differently.
fn classify_arg(t: &Term) -> ArgShape {
    // A binary is NOT a list -- OTP rejects it like a tuple/atom/integer.
    let (mut head, mut tail) = match t.view() {
        ReprView::Nil => return ArgShape::ProperListFails, // [] : proper, empty -> einval
        ReprView::Cons(h, tl) => (h, tl),
        _ => return ArgShape::NonList,
    };
    let mut bytes = Vec::new();
    let mut all_bytes = true;
    loop {
        match head.view() {
            ReprView::Int(n) if (0..=255).contains(&n) => bytes.push(n as u8),
            // A non-byte element (out-of-range / negative / non-integer) means
            // the list is proper-but-not-a-byte-charlist; OTP parses it and the
            // grammar fails -> einval. Keep walking to confirm the spine is
            // proper (an improper tail still raises function_clause).
            _ => all_bytes = false,
        }
        match tail.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, tl) => {
                head = h;
                tail = tl;
            }
            // Improper tail -> OTP's list recursion raises function_clause.
            _ => return ArgShape::Improper,
        }
    }
    if all_bytes {
        match String::from_utf8(bytes) {
            Ok(s) => ArgShape::String(s),
            // Valid bytes that are not valid UTF-8 still form a charlist OTP
            // would parse and reject grammatically -> einval.
            Err(_) => ArgShape::ProperListFails,
        }
    } else {
        ArgShape::ProperListFails
    }
}

/// The four IPv4 octets as an Erlang `{A, B, C, D}` tuple.
fn ipv4_tuple(addr: Ipv4Addr) -> Term {
    let o = addr.octets();
    Term::tuple(vec![
        Term::from(o[0] as i64),
        Term::from(o[1] as i64),
        Term::from(o[2] as i64),
        Term::from(o[3] as i64),
    ])
}

/// The eight IPv6 16-bit segments as an Erlang 8-tuple.
fn ipv6_tuple(addr: Ipv6Addr) -> Term {
    Term::tuple(
        addr.segments()
            .iter()
            .map(|&s| Term::from(s as i64))
            .collect(),
    )
}

/// Parse an IPv4 literal in OTP's *non-strict* grammar. Returns `None` on any
/// malformed input.
///
/// This is `inet_parse:ipv4_addr/1` (`lib/kernel/src/inet_parse.erl`), whose
/// own header describes the grammar as
///
/// ```text
///    d1.d2.d3.d4
///    d1.d2.d4
///    d1.d4
///    d4
/// Any d may be octal, hexadecimal or decimal by C language standards.
/// d4 fills all LSB bytes. This is legacy behaviour from Solaris
/// and FreeBSD. And partly Linux that behave the same except
/// it does not accept hexadecimal.
/// ```
///
/// Two consequences are easy to miss and were both wrong here before.
///
/// The trailing field is **not** one octet: it expands to fill every octet the
/// leading fields did not claim. `"10.12345"` is `{10,0,48,57}` -- 12345 as a
/// 24-bit big-endian number -- not a rejection, and a bare `"2130706433"` is
/// `{127,0,0,1}`.
///
/// A field's base follows C: a `0x` / `0X` prefix means hex, a bare leading
/// `0` means **octal**, anything else decimal. `"010.0.0.1"` is therefore
/// `{8,0,0,1}`, not `{10,0,0,1}`; reading it as decimal is a silently wrong
/// address rather than a rejection. `"09.0.0.1"` has no valid octal reading and
/// is `{error, einval}`.
///
/// Probed on OTP 29.0.5 via `inet:parse_ipv4_address/1`.
fn parse_ipv4_relaxed(s: &str) -> Option<Ipv4Addr> {
    // Fields in source order. OTP accumulates them reversed; the arms below
    // name them the way `ipv4_addr/1`'s clause heads do after un-reversing.
    let fields = ipv4_fields(s.as_bytes())?;
    match fields[..] {
        // `[D] when D < (1 bsl 32)` -- one field fills all four octets.
        [d] if d < (1 << 32) => Some(Ipv4Addr::from((d as u32).to_be_bytes())),
        // `[D,D1] when D < (1 bsl 24), D1 < 256`
        [d1, d] if d < (1 << 24) && d1 < 256 => {
            let b = (d as u32).to_be_bytes();
            Some(Ipv4Addr::new(d1 as u8, b[1], b[2], b[3]))
        }
        // `[D,D2,D1] when D < (1 bsl 16), (D2 bor D1) < 256`
        [d1, d2, d] if d < (1 << 16) && (d1 | d2) < 256 => {
            let b = (d as u16).to_be_bytes();
            Some(Ipv4Addr::new(d1 as u8, d2 as u8, b[0], b[1]))
        }
        // `[D4,D3,D2,D1] when (D4 bor D3 bor D2 bor D1) < 256`
        [d1, d2, d3, d4] if (d1 | d2 | d3 | d4) < 256 => {
            Some(Ipv4Addr::new(d1 as u8, d2 as u8, d3 as u8, d4 as u8))
        }
        _ => None,
    }
}

/// Split an IPv4 literal into its dot-separated numeric fields, in source
/// order. Mirrors `inet_parse:ipv4_addr/2`.
fn ipv4_fields(mut cs: &[u8]) -> Option<Vec<i64>> {
    let mut fields: Vec<i64> = Vec::with_capacity(4);
    loop {
        // `ipv4_addr([_|_], [_,_,_,_])` -- the early bailout for a fifth field.
        if !cs.is_empty() && fields.len() == 4 {
            return None;
        }
        // The base prefixes, in OTP's clause order: `0x` / `0X`, then a bare
        // leading `0`, then plain decimal. `strip0/1` drops the leading zeros
        // that would otherwise eat the digit budget.
        let (rest, seed, base, budget) = if let Some(rest) = strip_hex_prefix(cs) {
            (strip0(rest), Vec::new(), 16, 8)
        } else if let Some(rest) = cs.strip_prefix(b"0") {
            (strip0(rest), vec![b'0'], 8, 11)
        } else {
            (cs, Vec::new(), 10, 10)
        };
        let (value, tail) = ipv4_field(rest, budget, seed, base)?;
        fields.push(value);
        match tail {
            [] => return Some(fields),
            // `{D,[$.|[_|_]=Cs]}` -- a dot must be followed by another field.
            [b'.', more @ ..] if !more.is_empty() => cs = more,
            _ => return None,
        }
    }
}

/// Consume one numeric field. Mirrors `inet_parse:ipv4_field/4`.
///
/// `budget` is OTP's `N`, the cap on how many characters one field may
/// contribute, which is what keeps `"012345678901"` and other over-long fields
/// out. `seed` carries the `[$0]` the octal clause pre-loads.
fn ipv4_field(
    cs: &[u8],
    mut budget: usize,
    mut digits: Vec<u8>,
    base: u32,
) -> Option<(i64, &[u8])> {
    let mut i = 0;
    loop {
        if i == cs.len() || cs[i] == b'.' {
            return Some((list_to_integer(&digits, base)?, &cs[i..]));
        }
        // `ipv4_field("0"++_, _, [], _)` -- a leading zero survived `strip0`,
        // which only happens for `"0x0"` and friends.
        if cs[i] == b'0' && digits.is_empty() {
            return None;
        }
        if budget == 0 {
            return None;
        }
        digits.push(cs[i]);
        budget -= 1;
        i += 1;
    }
}

/// Drop leading `0` characters. Mirrors `inet_parse:strip0/1`.
fn strip0(cs: &[u8]) -> &[u8] {
    let mut i = 0;
    while i < cs.len() && cs[i] == b'0' {
        i += 1;
    }
    &cs[i..]
}

/// Match a `0x` or `0X` prefix, returning the remainder.
fn strip_hex_prefix(cs: &[u8]) -> Option<&[u8]> {
    cs.strip_prefix(b"0x").or_else(|| cs.strip_prefix(b"0X"))
}

/// `erlang:list_to_integer(Digits, Base)` followed by `ipv4_field/2`'s
/// `V < 0 -> badarg` check.
///
/// The sign handling is not decoration: `list_to_integer/2` accepts a leading
/// `+` or `-`, so `"0x+f.1.2.3"` really is `{15,1,2,3}` on OTP 29.0.5, and a
/// negative field really is the `V < 0` rejection rather than a parse failure.
fn list_to_integer(digits: &[u8], base: u32) -> Option<i64> {
    let (negative, body) = match digits.split_first() {
        Some((b'+', rest)) => (false, rest),
        Some((b'-', rest)) => (true, rest),
        _ => (false, digits),
    };
    if body.is_empty() {
        return None;
    }
    let mut value: i64 = 0;
    for &c in body {
        let digit = (c as char).to_digit(base)?;
        value = value
            .checked_mul(i64::from(base))?
            .checked_add(i64::from(digit))?;
    }
    if negative {
        value = -value;
    }
    (value >= 0).then_some(value)
}

/// Map a rejected (non-`String`) `ArgShape` to the outcome OTP's **catch-all**
/// parsers (`strict_address/1`, `address/1`) produce: `{error,einval}` for a
/// non-list or a failing proper list, but `function_clause` for an improper
/// list (the list recursion pattern-matches the bad tail).
fn catchall_reject(shape: ArgShape) -> Result<Term, Exception> {
    match shape {
        ArgShape::String(_) => unreachable!("caller handles the String arm"),
        ArgShape::Improper => Err(function_clause()),
        ArgShape::ProperListFails | ArgShape::NonList => Ok(einval()),
    }
}

/// Map a rejected (non-`String`) `ArgShape` to the outcome OTP's **bare** (no
/// catch-all) parsers (`ipv4_address/1`, `ipv6_address/1`,
/// `ipv4strict_address/1`) produce: `{error,einval}` only for a failing proper
/// list; `function_clause` for an improper list or a non-list.
fn bare_reject(shape: ArgShape) -> Result<Term, Exception> {
    match shape {
        ArgShape::String(_) => unreachable!("caller handles the String arm"),
        ArgShape::ProperListFails => Ok(einval()),
        ArgShape::Improper | ArgShape::NonList => Err(function_clause()),
    }
}

// ---------------------------------------------------------------------------
// Strict variants -- Rust's FromStr matches OTP's strict grammar exactly.
// ---------------------------------------------------------------------------

/// `inet:parse_ipv4strict_address(String) -> {ok, ip4()} | {error, einval}`
///
/// OTP: `inet:parse_ipv4strict_address/1` delegates to
/// `inet_parse:ipv4strict_address/1`.
#[dreamvm_bif_macro::bif(
    module = "inet",
    name = "parse_ipv4strict_address",
    arity = 1,
    cost = 3
)]
pub fn bif_parse_ipv4strict_address_1(arg: Term) -> Result<Term, Exception> {
    // Bare (no catch-all) parser: non-list / improper -> function_clause;
    // a proper-but-failing list -> einval.
    let s = match classify_arg(&arg) {
        ArgShape::String(s) => s,
        other => return bare_reject(other),
    };
    Ok(match s.parse::<Ipv4Addr>() {
        Ok(a) => ok_tuple(ipv4_tuple(a)),
        Err(_) => einval(),
    })
}

/// `inet:parse_ipv6strict_address(String) -> {ok, ip6()} | {error, einval}`
///
/// OTP: `inet_parse:ipv6strict_address/1`.
#[dreamvm_bif_macro::bif(
    module = "inet",
    name = "parse_ipv6strict_address",
    arity = 1,
    cost = 3
)]
pub fn bif_parse_ipv6strict_address_1(arg: Term) -> Result<Term, Exception> {
    // `ipv6strict_address/1` returns `{error,einval}` for EVERY non-`string()`
    // shape (its `try ... catch error:badarg` wrapper fires, and even an
    // improper list is tolerated by the `ipv6_addr` split) -- unlike the other
    // five, an improper list is einval here, not function_clause.
    let s = match classify_arg(&arg) {
        ArgShape::String(s) => s,
        ArgShape::ProperListFails | ArgShape::Improper | ArgShape::NonList => {
            return Ok(einval());
        }
    };
    Ok(match s.parse::<Ipv6Addr>() {
        Ok(a) => ok_tuple(ipv6_tuple(a)),
        Err(_) => einval(),
    })
}

/// `inet:parse_strict_address(String) -> {ok, ip()} | {error, einval}`
///
/// Tries the strict IPv4 grammar first, then strict IPv6.
/// OTP: `inet_parse:strict_address/1`.
#[dreamvm_bif_macro::bif(module = "inet", name = "parse_strict_address", arity = 1, cost = 4)]
pub fn bif_parse_strict_address_1(arg: Term) -> Result<Term, Exception> {
    // Catch-all parser: non-list / failing-proper-list -> einval (e.g. the
    // `{0,0,0,0}` listen-address tuple `ssh:daemon_info/1` passes here);
    // improper list -> function_clause.
    let s = match classify_arg(&arg) {
        ArgShape::String(s) => s,
        other => return catchall_reject(other),
    };
    if let Ok(a) = s.parse::<Ipv4Addr>() {
        return Ok(ok_tuple(ipv4_tuple(a)));
    }
    Ok(match s.parse::<Ipv6Addr>() {
        Ok(a) => ok_tuple(ipv6_tuple(a)),
        Err(_) => einval(),
    })
}

// ---------------------------------------------------------------------------
// Non-strict variants -- accept the abbreviated IPv4 forms.
// ---------------------------------------------------------------------------

/// `inet:parse_ipv4_address(String) -> {ok, ip4()} | {error, einval}`
///
/// OTP: `inet_parse:ipv4_address/1` (the abbreviated `d8/d4/d2/d1` forms).
#[dreamvm_bif_macro::bif(module = "inet", name = "parse_ipv4_address", arity = 1, cost = 3)]
pub fn bif_parse_ipv4_address_1(arg: Term) -> Result<Term, Exception> {
    // Bare parser: non-list / improper -> function_clause; failing proper list
    // -> einval.
    let s = match classify_arg(&arg) {
        ArgShape::String(s) => s,
        other => return bare_reject(other),
    };
    Ok(match parse_ipv4_relaxed(&s) {
        Some(a) => ok_tuple(ipv4_tuple(a)),
        None => einval(),
    })
}

/// `inet:parse_ipv6_address(String) -> {ok, ip6()} | {error, einval}`
///
/// OTP's `inet_parse:ipv6_address/1` FIRST tries the
/// relaxed `ipv4_address/1` and, on success, returns an IPv4-mapped IPv6
/// address `{0,0,0,0,0,16#ffff,(D1<<8)|D2,(D3<<8)|D4}`:
///
/// ```erlang
/// ipv6_address(Cs) ->
///     case ipv4_address(Cs) of
///         {ok,{D1,D2,D3,D4}} ->
///             {ok,{0,0,0,0,0,16#ffff,(D1 bsl 8) bor D2,(D3 bsl 8) bor D4}};
///         _ -> ipv6strict_address(Cs)
///     end.
/// ```
///
/// So a bare IPv4 string, including the abbreviated forms (`"1.2.3"`,
/// `"1.2"`, `"1"`), parses as a v4-mapped IPv6, NOT `einval`. Only if the
/// relaxed IPv4 grammar fails does it fall through to the strict IPv6 parser
/// (RFC 4291: `::` compression + embedded IPv4). `Ipv4Addr::to_ipv6_mapped`
/// produces exactly OTP's `::ffff:a.b.c.d` segment layout.
#[dreamvm_bif_macro::bif(module = "inet", name = "parse_ipv6_address", arity = 1, cost = 3)]
pub fn bif_parse_ipv6_address_1(arg: Term) -> Result<Term, Exception> {
    // Bare parser (routes through the `is_list/1`-guarded `ipv4_address/1` then
    // the bare `ipv6_addr` clauses): non-list / improper -> function_clause;
    // failing proper list -> einval.
    let s = match classify_arg(&arg) {
        ArgShape::String(s) => s,
        other => return bare_reject(other),
    };
    // OTP tries the relaxed IPv4 grammar first; a hit becomes a v4-mapped v6.
    if let Some(v4) = parse_ipv4_relaxed(&s) {
        return Ok(ok_tuple(ipv6_tuple(v4.to_ipv6_mapped())));
    }
    Ok(match s.parse::<Ipv6Addr>() {
        Ok(a) => ok_tuple(ipv6_tuple(a)),
        Err(_) => einval(),
    })
}

/// `inet:parse_address(String) -> {ok, ip()} | {error, einval}`
///
/// Tries the non-strict IPv4 grammar first, then IPv6.
/// OTP: `inet_parse:address/1`.
#[dreamvm_bif_macro::bif(module = "inet", name = "parse_address", arity = 1, cost = 4)]
pub fn bif_parse_address_1(arg: Term) -> Result<Term, Exception> {
    // Catch-all parser: non-list / failing-proper-list -> einval; improper
    // list -> function_clause.
    let s = match classify_arg(&arg) {
        ArgShape::String(s) => s,
        other => return catchall_reject(other),
    };
    if let Some(a) = parse_ipv4_relaxed(&s) {
        return Ok(ok_tuple(ipv4_tuple(a)));
    }
    Ok(match s.parse::<Ipv6Addr>() {
        Ok(a) => ok_tuple(ipv6_tuple(a)),
        Err(_) => einval(),
    })
}

// ---------------------------------------------------------------------------
// ntoa -- the inverse (address tuple -> canonical string).
// ---------------------------------------------------------------------------

/// `inet:ntoa(ip_address()) -> string() | {error, einval}`
///
/// Render an IPv4 4-tuple or IPv6 8-tuple as its canonical (RFC 5952 for IPv6)
/// textual form. OTP: `inet_parse:ntoa/1`. Returns `{error, einval}` for a term
/// that is not a well-formed address tuple (matching OTP, which does NOT raise).
#[dreamvm_bif_macro::bif(module = "inet", name = "ntoa", arity = 1, cost = 3)]
pub fn bif_ntoa_1(arg: Term) -> Result<Term, Exception> {
    let ReprView::Tuple(elems) = arg.view() else {
        return Ok(einval());
    };
    // Each element must be a small non-negative integer in range.
    let read = |t: &Term, max: i64| -> Option<i64> {
        match t.view() {
            ReprView::Int(i) if i >= 0 && i <= max => Some(i),
            _ => None,
        }
    };
    let text = match elems.len() {
        4 => {
            let mut o = [0u8; 4];
            for (slot, e) in o.iter_mut().zip(elems) {
                match read(e, 255) {
                    Some(v) => *slot = v as u8,
                    None => return Ok(einval()),
                }
            }
            Ipv4Addr::new(o[0], o[1], o[2], o[3]).to_string()
        }
        8 => {
            let mut s = [0u16; 8];
            for (slot, e) in s.iter_mut().zip(elems) {
                match read(e, 0xFFFF) {
                    Some(v) => *slot = v as u16,
                    None => return Ok(einval()),
                }
            }
            Ipv6Addr::new(s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]).to_string()
        }
        _ => return Ok(einval()),
    };
    // OTP returns a string() (char list).
    Ok(string_to_charlist(&text))
}

/// Build an Erlang char list (`string()`) from ASCII text.
fn string_to_charlist(s: &str) -> Term {
    let mut list = Term::nil();
    for &b in s.as_bytes().iter().rev() {
        list = Term::cons(Term::from(b as i64), list);
    }
    list
}

#[cfg(test)]
mod tests {
    //! Every expected value here was captured live from OTP 29.0.5
    //! (`mise exec -- escript`, `inet:parse_*` / `inet:ntoa`). The parsers are
    //! pure, so the unit test is a true differential against C BEAM.
    use super::*;
    use erly_symbols::Atom;

    /// `{A,B,C,D}` / `{S0..S7}` tuple equality helper: render the result term
    /// as a comparable Vec of element ints (panics if not `{ok, Tuple}`).
    fn ok_ints(t: &Term) -> Vec<i64> {
        let ReprView::Tuple(top) = t.view() else {
            panic!("expected a 2-tuple, got {t:?}");
        };
        assert_eq!(top.len(), 2, "expected {{ok, Inner}}");
        assert!(
            matches!(top[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "expected ok tag"
        );
        let ReprView::Tuple(inner) = top[1].view() else {
            panic!("expected an address tuple");
        };
        inner
            .iter()
            .map(|e| match e.view() {
                ReprView::Int(i) => i,
                other => panic!("non-int address element: {other:?}"),
            })
            .collect()
    }

    fn is_einval(t: &Term) -> bool {
        match t.view() {
            ReprView::Tuple(top) if top.len() == 2 => {
                matches!(top[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error")
                    && matches!(top[1].view(), ReprView::Atom(a) if a.atom().as_str() == "einval")
            }
            _ => false,
        }
    }

    fn cl(s: &str) -> Term {
        string_to_charlist(s)
    }

    #[test]
    fn ipv4_strict_matches_otp() {
        // OTP 29.0.5: {ok,{1,2,3,4}}; leading zero / short form / out-of-range
        // / non-digit all -> {error,einval}.
        assert_eq!(ipv4_strict(&cl("1.2.3.4")), vec![1, 2, 3, 4]);
        assert_eq!(ipv4_strict(&cl("0.0.0.0")), vec![0, 0, 0, 0]);
        assert_eq!(
            ipv4_strict(&cl("255.255.255.255")),
            vec![255, 255, 255, 255]
        );
        for bad in [
            "01.2.3.4",
            "1.2.3",
            "256.0.0.1",
            "h",
            "1.2.3.4.5",
            " 1.2.3.4",
        ] {
            assert!(
                is_einval(&bif_parse_ipv4strict_address_1_inner(cl(bad)).unwrap()),
                "{bad:?} must be einval (strict)"
            );
        }
    }

    fn ipv4_strict(arg: &Term) -> Vec<i64> {
        ok_ints(&bif_parse_ipv4strict_address_1_inner(arg.clone()).unwrap())
    }

    #[test]
    fn ipv6_strict_matches_otp() {
        // OTP 29.0.5: "::1" -> {0,0,0,0,0,0,0,1}; "::ffff:1.2.3.4" embeds IPv4.
        assert_eq!(
            ok_ints(&bif_parse_ipv6strict_address_1_inner(cl("::1")).unwrap()),
            vec![0, 0, 0, 0, 0, 0, 0, 1]
        );
        assert_eq!(
            ok_ints(&bif_parse_ipv6strict_address_1_inner(cl("2001:db8::1")).unwrap()),
            vec![8193, 3512, 0, 0, 0, 0, 0, 1]
        );
        assert_eq!(
            ok_ints(&bif_parse_ipv6strict_address_1_inner(cl("::ffff:1.2.3.4")).unwrap()),
            vec![0, 0, 0, 0, 0, 65535, 258, 772]
        );
        for bad in ["h", "1.2.3.4", "2001:db8::1::2"] {
            assert!(
                is_einval(&bif_parse_ipv6strict_address_1_inner(cl(bad)).unwrap()),
                "{bad:?} must be einval (strict v6)"
            );
        }
    }

    #[test]
    fn ipv6_relaxed_maps_bare_ipv4_like_otp() {
        // OTP 29.0.5: the *non-strict* `inet:parse_ipv6_address/1` tries the
        // relaxed IPv4 grammar first and, on a hit, returns the v4-mapped IPv6
        // address `{0,0,0,0,0,16#ffff,(D1<<8)|D2,(D3<<8)|D4}` -- including the
        // abbreviated forms. (The strict variant rejects all of these.)
        let f = |s: &str| ok_ints(&bif_parse_ipv6_address_1_inner(cl(s)).unwrap());
        assert_eq!(f("1.2.3.4"), vec![0, 0, 0, 0, 0, 65535, 258, 772]);
        assert_eq!(f("1.2.3"), vec![0, 0, 0, 0, 0, 65535, 258, 3]);
        assert_eq!(f("1.2"), vec![0, 0, 0, 0, 0, 65535, 256, 2]);
        assert_eq!(f("1"), vec![0, 0, 0, 0, 0, 65535, 0, 1]);
        // A real v6 literal still parses as itself.
        assert_eq!(f("::1"), vec![0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(f("::ffff:1.2.3.4"), vec![0, 0, 0, 0, 0, 65535, 258, 772]);
        // An out-of-range v4 string fails the relaxed grammar AND the v6
        // grammar -> einval (OTP 29.0.5).
        assert!(is_einval(
            &bif_parse_ipv6_address_1_inner(cl("256.1.1.1")).unwrap()
        ));
    }

    #[test]
    fn ipv4_relaxed_short_forms_match_otp() {
        // OTP 29.0.5 abbreviated forms. The trailing field is not one octet:
        // it expands to fill every octet the leading fields did not claim.
        let f = |s: &str| ok_ints(&bif_parse_ipv4_address_1_inner(cl(s)).unwrap());
        assert_eq!(f("1.2.3.4"), vec![1, 2, 3, 4]);
        assert_eq!(f("1.2.3"), vec![1, 2, 0, 3]);
        assert_eq!(f("1.2"), vec![1, 0, 0, 2]);
        assert_eq!(f("1"), vec![0, 0, 0, 1]);
        // Out-of-range / empty field still einval.
        assert!(is_einval(
            &bif_parse_ipv4_address_1_inner(cl("256.0.0.1")).unwrap()
        ));
        assert!(is_einval(
            &bif_parse_ipv4_address_1_inner(cl("1..2")).unwrap()
        ));
    }

    /// The full `inet_parse:ipv4_addr/1` grammar, captured from OTP 29.0.5 by
    /// feeding each string to `inet:parse_ipv4_address/1`.
    ///
    /// The interesting rows are the ones DREAM used to get wrong. `"010.0.0.1"`
    /// is octal and therefore `{8,0,0,1}`, which a decimal reading turns into a
    /// silently wrong address rather than a rejection. `"10.12345"`,
    /// `"2130706433"` and `"0x7f000001"` are valid addresses a
    /// per-field-is-one-octet reading rejects outright. The digit budget
    /// (`ipv4_field/4`'s `N`) is what makes `"012345678901"` and
    /// `"0x100000000"` fail, and `list_to_integer/2`'s sign handling is what
    /// makes `"0x+f.1.2.3"` succeed and `"-1.2.3.4"` fail.
    #[test]
    fn ipv4_relaxed_grammar_matches_otp_case_for_case() {
        let ok: &[(&str, [i64; 4])] = &[
            ("1.2.3.4", [1, 2, 3, 4]),
            ("1.2.3", [1, 2, 0, 3]),
            ("1.2", [1, 0, 0, 2]),
            ("1", [0, 0, 0, 1]),
            ("01.2.3.4", [1, 2, 3, 4]),
            ("010.0.0.1", [8, 0, 0, 1]),
            ("0177.0.0.1", [127, 0, 0, 1]),
            ("0x7f.0.0.1", [127, 0, 0, 1]),
            ("0X7F.0.0.1", [127, 0, 0, 1]),
            ("0xff.0.0.1", [255, 0, 0, 1]),
            ("0x7f000001", [127, 0, 0, 1]),
            ("2130706433", [127, 0, 0, 1]),
            ("4294967295", [255, 255, 255, 255]),
            ("16777216", [1, 0, 0, 0]),
            ("10.12345", [10, 0, 48, 57]),
            ("10.0.1234", [10, 0, 4, 210]),
            ("00.0.0.1", [0, 0, 0, 1]),
            ("0", [0, 0, 0, 0]),
            ("0x+f.1.2.3", [15, 1, 2, 3]),
            ("+1.2.3.4", [1, 2, 3, 4]),
            ("1.0x2.3.4", [1, 2, 3, 4]),
        ];
        for (input, want) in ok {
            assert_eq!(
                ok_ints(&bif_parse_ipv4_address_1_inner(cl(input)).unwrap()),
                want.to_vec(),
                "inet:parse_ipv4_address({input:?})"
            );
        }

        let einval: &[&str] = &[
            "4294967296",
            "0.0.0.256",
            "0x",
            "0x0.1.2.3",
            "-1.2.3.4",
            "1.2.3.4.5",
            "012345678901",
            "09.0.0.1",
            "1.2.3.",
            "1..2.3",
            "1.16777216",
            "1.2.65536",
            "1.2.3.256",
            "0x100000000",
            "0xg.1.2.3",
            "1.2.3.4 ",
            " 1.2.3.4",
            "",
        ];
        for input in einval {
            assert!(
                is_einval(&bif_parse_ipv4_address_1_inner(cl(input)).unwrap()),
                "inet:parse_ipv4_address({input:?}) must be {{error, einval}}"
            );
        }
    }

    #[test]
    fn parse_address_and_strict_pick_the_right_family() {
        // parse_address: relaxed v4 first, then v6.
        assert_eq!(
            ok_ints(&bif_parse_address_1_inner(cl("1.2.3")).unwrap()),
            vec![1, 2, 0, 3]
        );
        assert_eq!(
            ok_ints(&bif_parse_address_1_inner(cl("::1")).unwrap()),
            vec![0, 0, 0, 0, 0, 0, 0, 1]
        );
        // parse_strict_address: strict v4 rejects "1.2.3"; "1.2.3.4" -> v4.
        assert!(is_einval(
            &bif_parse_strict_address_1_inner(cl("1.2.3")).unwrap()
        ));
        assert_eq!(
            ok_ints(&bif_parse_strict_address_1_inner(cl("1.2.3.4")).unwrap()),
            vec![1, 2, 3, 4]
        );
    }

    #[test]
    fn ntoa_round_trips_otp_canonical_forms() {
        // OTP 29.0.5: inet:ntoa({1,2,3,4}) = "1.2.3.4"; ntoa(v6-loopback) = "::1".
        let v4 = bif_ntoa_1_inner(Term::tuple(vec![
            Term::from(1i64),
            Term::from(2i64),
            Term::from(3i64),
            Term::from(4i64),
        ]))
        .unwrap();
        assert_eq!(crate::tcp::collect_list_bytes_pub(&v4).unwrap(), b"1.2.3.4");

        let mut segs: Vec<Term> = (0..8).map(|_| Term::from(0i64)).collect();
        segs[7] = Term::from(1i64);
        let v6 = bif_ntoa_1_inner(Term::tuple(segs)).unwrap();
        assert_eq!(crate::tcp::collect_list_bytes_pub(&v6).unwrap(), b"::1");

        // A non-address tuple / out-of-range element -> {error, einval}.
        assert!(is_einval(
            &bif_ntoa_1_inner(Term::tuple(vec![Term::from(999i64); 4])).unwrap()
        ));
        assert!(is_einval(&bif_ntoa_1_inner(Term::from(42i64)).unwrap()));
    }

    fn is_function_clause(exc: &Exception) -> bool {
        matches!(exc.value.view(), ReprView::Atom(a) if a.atom().as_str() == "function_clause")
    }

    /// The expected outcome of a parse BIF on a non-address argument.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Outcome {
        Einval,
        FunctionClause,
    }

    /// Assert a BIF result (the `Result<Term, Exception>` from `_inner`) matches
    /// the expected `Outcome`.
    fn assert_outcome(res: Result<Term, Exception>, want: Outcome, label: &str) {
        match (want, res) {
            (Outcome::Einval, Ok(t)) => {
                assert!(
                    is_einval(&t),
                    "{label}: expected {{error,einval}}, got {t:?}"
                )
            }
            (Outcome::Einval, Err(e)) => {
                panic!(
                    "{label}: expected {{error,einval}}, got raise {:?}",
                    e.value
                )
            }
            (Outcome::FunctionClause, Err(e)) => assert!(
                is_function_clause(&e),
                "{label}: expected error:function_clause, got raise {:?}",
                e.value
            ),
            (Outcome::FunctionClause, Ok(t)) => {
                panic!("{label}: expected error:function_clause, got {t:?}")
            }
        }
    }

    /// The full non-address-argument contract, captured live from OTP 29.0.5
    /// across all six parse BIFs x the shape classes. OTP accepts only a
    /// `string()` (charlist); the rejection outcome is determined by the
    /// argument's **shape**, and it is NOT uniform:
    ///
    /// ```text
    /// shape \ BIF      strict  addr  v6strict  v4    v6    v4strict
    /// non-list*        einval  einval einval   func  func  func
    /// improper list    func    func   einval   func  func  func
    /// proper-bad-list  einval  einval einval   einval einval einval
    /// ```
    ///
    /// (* non-list = binary / tuple / atom / integer -- a binary is NOT a
    /// `string()`, so OTP rejects it exactly like a tuple.)
    ///
    /// The split traces to `inet_parse` (OTP 29.0.5 `lib/kernel/src/inet_parse.erl`):
    /// `strict_address/1` and `address/1` have a catch-all `f(_) -> {error,einval}`
    /// (non-list -> einval) but their list recursion raises `function_clause` on an
    /// improper tail; `ipv6strict_address/1` wraps `ipv6_addr` in
    /// `try ... catch error:badarg -> {error,einval}` and its `binary:split` tolerates
    /// the improper tail, so it is einval for every non-string shape; the bare
    /// `ipv4_address/1`, `ipv6_address/1`, `ipv4strict_address/1` have no catch-all
    /// (non-list / improper -> function_clause) but a proper list runs the grammar
    /// and fails to `{error,einval}` via the inner `error:badarg` catch.
    ///
    /// Regression: previously all six raised `error:badarg` for every non-string
    /// shape (and wrongly *accepted* binaries), which crashed `ssh:daemon_info/1`
    /// -- it calls `inet:parse_strict_address({0,0,0,0})` on the daemon's listen
    /// address tuple and expects `{error,einval}`.
    #[test]
    fn non_address_argument_matches_otp_per_function_and_shape() {
        use Outcome::{Einval as E, FunctionClause as F};

        // The six BIFs, in column order: strict, addr, v6strict, v4, v6, v4strict.
        type Bif = fn(Term) -> Result<Term, Exception>;
        let bifs: [(&str, Bif); 6] = [
            ("strict", bif_parse_strict_address_1_inner),
            ("addr", bif_parse_address_1_inner),
            ("v6strict", bif_parse_ipv6strict_address_1_inner),
            ("v4", bif_parse_ipv4_address_1_inner),
            ("v6", bif_parse_ipv6_address_1_inner),
            ("v4strict", bif_parse_ipv4strict_address_1_inner),
        ];

        // Shapes paired with the per-column expected outcomes (same column
        // order as `bifs`).
        let improper = Term::cons(Term::int(49), Term::int(50)); // [49|50]
        let big_cp = Term::cons(Term::int(0x110000), Term::nil()); // proper, bad int
        let cases: [(&str, Term, [Outcome; 6]); 5] = [
            // non-list shapes -> einval (catch-all) / function_clause (bare)
            (
                "binary",
                Term::binary(b"1.2.3.4".to_vec()),
                [E, E, E, F, F, F],
            ),
            (
                "tuple",
                Term::tuple(vec![Term::int(1), Term::int(2), Term::int(3), Term::int(4)]),
                [E, E, E, F, F, F],
            ),
            (
                "atom",
                Term::atom(Atom::from_utf8(b"an_atom").unwrap()),
                [E, E, E, F, F, F],
            ),
            // improper list -> function_clause EXCEPT v6strict (einval)
            ("improper", improper, [F, F, E, F, F, F]),
            // proper list with a non-byte element -> einval everywhere
            ("big_codepoint", big_cp, [E, E, E, E, E, E]),
        ];

        for (shape_name, term, wants) in cases {
            for ((bif_name, bif), want) in bifs.iter().zip(wants) {
                assert_outcome(
                    bif(term.clone()),
                    want,
                    &format!("{bif_name}({shape_name})"),
                );
            }
        }
    }
}
