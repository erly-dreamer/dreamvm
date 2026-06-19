//! Pure IP-address string parsers: `inet:parse_ipv4_address/1`,
//! `parse_ipv4strict_address/1`, `parse_ipv6_address/1`,
//! `parse_ipv6strict_address/1`, `parse_address/1`, `parse_strict_address/1`,
//! and the inverse `inet:ntoa/1`.
//!
//! These are pure value transforms (no socket, no I/O) -- OTP implements them
//! in `lib/kernel/src/inet_parse.erl`. They are the classification primitives
//! `uri_string` (RFC 3986) uses to decide whether a host component is an IPv4
//! literal, an IPv6 literal, or a reg-name: `uri_string:validate_ipv4_address/1`
//! and `validate_ipv6_address/1` (`lib/stdlib/src/uri_string.erl:1529,1583`)
//! call the *strict* variants, and `classify_host/1` (line 2108) routes
//! `encode_host/1` through them. Without these, `uri_string:recompose/1` /
//! `normalize/1,2` / `parse/1` raise `undef` the moment a host is present --
//! a live BEAM-compat divergence (C BEAM produces the URI; DREAM crashed).
//!
//! # Strict vs non-strict (OTP semantics, verified against OTP 29.0.1)
//!
//! - **strict** (`*strict_address`): canonical dotted-decimal / RFC 5952 only.
//!   Rejects leading zeros (`01.2.3.4`), short forms (`1.2.3`), out-of-range
//!   octets, and surrounding whitespace. Rust's `std::net::Ipv4Addr` /
//!   `Ipv6Addr` `FromStr` match this exactly (cross-checked case-by-case).
//! - **non-strict** (`parse_ipv4_address` / `parse_ipv6_address`): additionally
//!   accept the historical "abbreviated" IPv4 forms `a.b.c` -> `a.b.0.c`,
//!   `a.b` -> `a.0.0.b`, `a` -> `0.0.0.a`, and leading zeros. OTP:
//!   `inet_parse:ipv4_address/1` (`d8/d4/d2/d1` clauses). The IPv6 non-strict
//!   form has no abbreviation beyond the strict grammar, so it delegates to the
//!   strict parser.

use std::net::{Ipv4Addr, Ipv6Addr};

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use crate::atoms::{atom_einval, atom_error, atom_ok};

/// `{ok, Inner}`.
fn ok_tuple(inner: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_ok()), inner])
}

/// `{error, einval}` -- the sole error every inet address parser returns.
fn einval() -> Term {
    Term::tuple(vec![Term::atom(atom_error()), Term::atom(atom_einval())])
}

fn badarg() -> Exception {
    Exception::error(Term::atom(crate::atoms::atom_badarg()))
}

/// Pull a flat byte string out of a charlist or binary argument. Any other
/// shape (e.g. a tuple, an improper list) is a `badarg`, mirroring OTP's
/// `inet_parse` which only accepts `string()` here.
fn arg_to_string(t: &Term) -> Result<String, Exception> {
    let bytes = match t.view() {
        ReprView::Binary(b) => b.to_vec(),
        ReprView::Cons(_, _) | ReprView::Nil => crate::tcp::collect_list_bytes_pub(t)?,
        _ => return Err(badarg()),
    };
    String::from_utf8(bytes).map_err(|_| badarg())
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

/// Parse an IPv4 literal in OTP's *non-strict* grammar, supporting the
/// abbreviated forms. Returns `None` on any malformed input.
///
/// OTP `inet_parse:ipv4_address/1` fills missing middle octets with zero:
///   `"a.b.c.d"` -> {a,b,c,d}
///   `"a.b.c"`   -> {a,b,0,c}
///   `"a.b"`     -> {a,0,0,b}
///   `"a"`       -> {0,0,0,a}
/// Each field is a decimal in 0..=255 (leading zeros allowed in this form).
fn parse_ipv4_relaxed(s: &str) -> Option<Ipv4Addr> {
    let fields: Vec<&str> = s.split('.').collect();
    if fields.is_empty() || fields.len() > 4 {
        return None;
    }
    let mut vals = Vec::with_capacity(fields.len());
    for f in &fields {
        // A field must be all ASCII digits and fit in a u8. OTP rejects empty
        // fields and non-digits.
        if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let v: u32 = f.parse().ok()?;
        if v > 255 {
            return None;
        }
        vals.push(v as u8);
    }
    // Expand abbreviated forms: the LAST field is the low octet; earlier fields
    // map to the high octets in order, with the gap zero-filled.
    let last = *vals.last().unwrap();
    let head = &vals[..vals.len() - 1];
    let mut octets = [0u8; 4];
    octets[3] = last;
    for (i, &b) in head.iter().enumerate() {
        octets[i] = b;
    }
    Some(Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]))
}

// ---------------------------------------------------------------------------
// Strict variants -- Rust's FromStr matches OTP's strict grammar exactly.
// ---------------------------------------------------------------------------

/// `inet:parse_ipv4strict_address(String) -> {ok, ip4()} | {error, einval}`
///
/// OTP: `lib/kernel/src/inet.erl` -> `inet_parse:ipv4strict_address/1`.
#[dreamvm_bif_macro::bif(
    module = "inet",
    name = "parse_ipv4strict_address",
    arity = 1,
    cost = 3
)]
pub fn bif_parse_ipv4strict_address_1(arg: Term) -> Result<Term, Exception> {
    let s = arg_to_string(&arg)?;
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
    let s = arg_to_string(&arg)?;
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
    let s = arg_to_string(&arg)?;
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
    let s = arg_to_string(&arg)?;
    Ok(match parse_ipv4_relaxed(&s) {
        Some(a) => ok_tuple(ipv4_tuple(a)),
        None => einval(),
    })
}

/// `inet:parse_ipv6_address(String) -> {ok, ip6()} | {error, einval}`
///
/// The IPv6 non-strict grammar adds no abbreviation over the strict form
/// (RFC 5952 already covers `::` compression + embedded IPv4), so this
/// delegates to Rust's `Ipv6Addr` parser -- verified equal to OTP's
/// `inet_parse:ipv6_address/1` on the embedded-IPv4 (`::ffff:1.2.3.4`) and
/// compression cases.
#[dreamvm_bif_macro::bif(module = "inet", name = "parse_ipv6_address", arity = 1, cost = 3)]
pub fn bif_parse_ipv6_address_1(arg: Term) -> Result<Term, Exception> {
    let s = arg_to_string(&arg)?;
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
    let s = arg_to_string(&arg)?;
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
    //! Every expected value here was captured live from OTP 29.0.1
    //! (`mise exec -- escript`, `inet:parse_*` / `inet:ntoa`). The parsers are
    //! pure, so the unit test is a true differential against C BEAM.
    use super::*;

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
        // OTP 29.0.1: {ok,{1,2,3,4}}; leading zero / short form / out-of-range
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
        // OTP 29.0.1: "::1" -> {0,0,0,0,0,0,0,1}; "::ffff:1.2.3.4" embeds IPv4.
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
    fn ipv4_relaxed_short_forms_match_otp() {
        // OTP 29.0.1 abbreviated forms: zero-fill the middle octets.
        let f = |s: &str| ok_ints(&bif_parse_ipv4_address_1_inner(cl(s)).unwrap());
        assert_eq!(f("1.2.3.4"), vec![1, 2, 3, 4]);
        assert_eq!(f("1.2.3"), vec![1, 2, 0, 3]);
        assert_eq!(f("1.2"), vec![1, 0, 0, 2]);
        assert_eq!(f("1"), vec![0, 0, 0, 1]);
        assert_eq!(f("01.2.3.4"), vec![1, 2, 3, 4]); // leading zero allowed (non-strict)
        // Out-of-range / empty field still einval.
        assert!(is_einval(
            &bif_parse_ipv4_address_1_inner(cl("256.0.0.1")).unwrap()
        ));
        assert!(is_einval(
            &bif_parse_ipv4_address_1_inner(cl("1..2")).unwrap()
        ));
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
        // OTP 29.0.1: inet:ntoa({1,2,3,4}) = "1.2.3.4"; ntoa(v6-loopback) = "::1".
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

    #[test]
    fn binary_argument_is_accepted() {
        // uri_string passes lists, but inet also accepts binaries here.
        assert_eq!(
            ok_ints(
                &bif_parse_ipv4strict_address_1_inner(Term::binary(b"1.2.3.4".to_vec())).unwrap()
            ),
            vec![1, 2, 3, 4]
        );
    }
}
