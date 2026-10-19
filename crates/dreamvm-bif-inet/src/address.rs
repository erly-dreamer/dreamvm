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

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall,
    NativeCallInstallRejection, RegionSetListVisit, TermRef, TermRefListItem,
};
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
use erly_symbols::Atom;

/// The shape split follows the entry and recursive clauses in OTP 29.0.5
/// `inet_parse.erl`. A binary is a non-list even when it contains address text.
enum ArgShape {
    String(String),
    ProperListFails,
    Improper,
    NonList,
}

#[derive(Clone, Copy)]
enum ParseMode {
    V4Strict,
    V6Strict,
    Strict,
    V4,
    V6,
    Address,
}

enum ParseOutcome {
    Address(IpAddr),
    Einval,
    FunctionClause,
}

#[derive(Clone, Copy)]
enum AddressFailure {
    SystemLimit,
    Corrupt,
}

fn projection<T>(value: Result<T, RegionSetTermProjectionRejection>) -> Result<T, AddressFailure> {
    value.map_err(|error| match error {
        RegionSetTermProjectionRejection::Allocation => AddressFailure::SystemLimit,
        _ => AddressFailure::Corrupt,
    })
}

/// Inspect the entire spine even after a bad character. An improper tail has
/// a different OTP outcome from a proper list with a bad element.
fn classify_arg(value: TermRef<'_>) -> Result<ArgShape, AddressFailure> {
    match projection(value.class())? {
        LexicalTermClass::Nil => return Ok(ArgShape::ProperListFails),
        LexicalTermClass::ListCell => {}
        _ => return Ok(ArgShape::NonList),
    }
    let mut bytes = Vec::new();
    let mut all_bytes = true;
    let mut allocation_failed = false;
    let end = projection(value.visit_list(usize::MAX, |item| match item {
        TermRefListItem::Element(element) => {
            match element.as_small() {
                Some(byte @ 0..=255) if all_bytes => {
                    if bytes.try_reserve(1).is_err() {
                        allocation_failed = true;
                        return false;
                    }
                    bytes.push(byte as u8);
                }
                Some(0..=255) => {}
                _ => all_bytes = false,
            }
            true
        }
        TermRefListItem::ImproperTail(_) => true,
    }))?;
    if allocation_failed {
        return Err(AddressFailure::SystemLimit);
    }
    match end {
        RegionSetListVisit::Improper { .. } => Ok(ArgShape::Improper),
        RegionSetListVisit::Proper { .. } if all_bytes => Ok(match String::from_utf8(bytes) {
            Ok(text) => ArgShape::String(text),
            Err(_) => ArgShape::ProperListFails,
        }),
        RegionSetListVisit::Proper { .. } => Ok(ArgShape::ProperListFails),
        RegionSetListVisit::Stopped { .. }
        | RegionSetListVisit::Limit { .. }
        | RegionSetListVisit::Cycle { .. } => Err(AddressFailure::Corrupt),
    }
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
pub(crate) fn parse_ipv4_relaxed(s: &str) -> Option<Ipv4Addr> {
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

/// Parse strict IPv6 addresses matching OTP's `inet_parse:ipv6_addr` rules,
/// including link-local (`fe80`) and multicast (`ff02`) zone suffixes (`%zone`).
pub(crate) fn parse_ipv6_strict(text: &str) -> Option<Ipv6Addr> {
    let Some((head, scope)) = text.split_once('%') else {
        return text.parse::<Ipv6Addr>().ok();
    };
    if head.contains('.') {
        return None;
    }
    let addr = head.parse::<Ipv6Addr>().ok()?;
    let mut segments = addr.segments();
    if !matches!(segments[0], 0xfe80 | 0xff02) || segments[1] != 0 {
        return None;
    }
    let scope_id = if let Some(rest) = scope.strip_prefix('0') {
        let mut acc: u32 = 0;
        for b in rest.bytes() {
            if !b.is_ascii_digit() {
                return None;
            }
            acc = acc.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
            if acc > 0xffff {
                return None;
            }
        }
        acc as u16
    } else {
        0_u16
    };
    segments[1] = scope_id;
    Some(Ipv6Addr::from(segments))
}

/// Return the shape-specific OTP result without constructing a resident term.
fn parse_address(shape: ArgShape, mode: ParseMode) -> ParseOutcome {
    let text = match shape {
        ArgShape::String(text) => text,
        ArgShape::ProperListFails => return ParseOutcome::Einval,
        bad @ (ArgShape::NonList | ArgShape::Improper) => {
            return match (mode, bad) {
                (ParseMode::V6Strict, _) => ParseOutcome::Einval,
                (ParseMode::Strict | ParseMode::Address, ArgShape::NonList) => ParseOutcome::Einval,
                _ => ParseOutcome::FunctionClause,
            };
        }
    };
    let address = match mode {
        ParseMode::V4Strict => text.parse::<Ipv4Addr>().ok().map(IpAddr::V4),
        ParseMode::V6Strict => parse_ipv6_strict(&text).map(IpAddr::V6),
        ParseMode::Strict => text
            .parse::<Ipv4Addr>()
            .ok()
            .map(IpAddr::V4)
            .or_else(|| parse_ipv6_strict(&text).map(IpAddr::V6)),
        ParseMode::V4 => parse_ipv4_relaxed(&text).map(IpAddr::V4),
        ParseMode::V6 => parse_ipv4_relaxed(&text)
            .map(|v4| IpAddr::V6(v4.to_ipv6_mapped()))
            .or_else(|| parse_ipv6_strict(&text).map(IpAddr::V6)),
        ParseMode::Address => parse_ipv4_relaxed(&text)
            .map(IpAddr::V4)
            .or_else(|| parse_ipv6_strict(&text).map(IpAddr::V6)),
    };
    address.map_or(ParseOutcome::Einval, ParseOutcome::Address)
}

fn raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected inet address BIF installs at most one terminal")
}

fn failure_exception(failure: AddressFailure) -> ExceptionSpec {
    match failure {
        AddressFailure::SystemLimit => ExceptionSpec::SystemLimit,
        AddressFailure::Corrupt => ExceptionSpec::RustPanic,
    }
}

fn install_exception(failure: NativeCallInstallRejection) -> ExceptionSpec {
    match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

fn error_einval(builder: &mut NativeBuild<'_, '_>) -> Result<(), RegionSetTermBuildRejection> {
    let error = builder.atom(Atom::known("error"))?;
    let einval = builder.atom(Atom::known("einval"))?;
    let result = builder.tuple(&[error, einval])?;
    builder.select(result)
}

fn build_ip<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    address: IpAddr,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut fields = Vec::new();
    fields
        .try_reserve_exact(if address.is_ipv4() { 4 } else { 8 })
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    match address {
        IpAddr::V4(address) => {
            for octet in address.octets() {
                fields.push(builder.small(i64::from(octet))?);
            }
        }
        IpAddr::V6(address) => {
            for segment in address.segments() {
                fields.push(builder.small(i64::from(segment))?);
            }
        }
    }
    builder.tuple(&fields)
}

fn parse_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    mode: ParseMode,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let shape = match args.with_term_ref(0, classify_arg) {
        Ok(Ok(shape)) => shape,
        Ok(Err(failure)) => return raise(call, failure_exception(failure)),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return raise(call, ExceptionSpec::RustPanic),
    };
    match parse_address(shape, mode) {
        ParseOutcome::FunctionClause => raise(call, ExceptionSpec::FunctionClause),
        ParseOutcome::Einval => call
            .return_built(args, &[], error_einval)
            .unwrap_or_else(|failure| raise(call, install_exception(failure))),
        ParseOutcome::Address(address) => call
            .return_built(args, &[], move |builder| {
                let address = build_ip(builder, address)?;
                let ok = builder.atom(Atom::known("ok"))?;
                let result = builder.tuple(&[ok, address])?;
                builder.select(result)
            })
            .unwrap_or_else(|failure| raise(call, install_exception(failure))),
    }
}

#[dreamvm_bif_macro::bif(
    module = "inet",
    name = "parse_ipv4strict_address",
    arity = 1,
    cost = 3
)]
pub fn bif_parse_ipv4strict_address_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    parse_terminal(call, args, ParseMode::V4Strict)
}

#[dreamvm_bif_macro::bif(
    module = "inet",
    name = "parse_ipv6strict_address",
    arity = 1,
    cost = 3
)]
pub fn bif_parse_ipv6strict_address_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    parse_terminal(call, args, ParseMode::V6Strict)
}

#[dreamvm_bif_macro::bif(module = "inet", name = "parse_strict_address", arity = 1, cost = 4)]
pub fn bif_parse_strict_address_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    parse_terminal(call, args, ParseMode::Strict)
}

#[dreamvm_bif_macro::bif(module = "inet", name = "parse_ipv4_address", arity = 1, cost = 3)]
pub fn bif_parse_ipv4_address_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    parse_terminal(call, args, ParseMode::V4)
}

#[dreamvm_bif_macro::bif(module = "inet", name = "parse_ipv6_address", arity = 1, cost = 3)]
pub fn bif_parse_ipv6_address_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    parse_terminal(call, args, ParseMode::V6)
}

#[dreamvm_bif_macro::bif(module = "inet", name = "parse_address", arity = 1, cost = 4)]
pub fn bif_parse_address_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    parse_terminal(call, args, ParseMode::Address)
}

/// Decode an address tuple while it is rooted by the selected call.
fn ntoa_text(value: TermRef<'_>) -> Result<Option<String>, AddressFailure> {
    let Some(arity @ (4 | 8)) = projection(value.tuple_arity())? else {
        return Ok(None);
    };
    let mut fields = [0u16; 8];
    for (index, slot) in fields[..arity].iter_mut().enumerate() {
        let Some(Some(small)) =
            projection(value.with_tuple_element(index, |child| child.as_small()))?
        else {
            return Ok(None);
        };
        let max = if arity == 4 { 255 } else { 65535 };
        if !(0..=max).contains(&small) {
            return Ok(None);
        }
        *slot = small as u16;
    }
    Ok(Some(if arity == 4 {
        Ipv4Addr::new(
            fields[0] as u8,
            fields[1] as u8,
            fields[2] as u8,
            fields[3] as u8,
        )
        .to_string()
    } else if matches!(fields[0], 0xfe80 | 0xff02) && fields[1] != 0 {
        let base = Ipv6Addr::new(
            fields[0], 0, fields[2], fields[3], fields[4], fields[5], fields[6], fields[7],
        );
        format!("{base}%0{}", fields[1])
    } else {
        Ipv6Addr::new(
            fields[0], fields[1], fields[2], fields[3], fields[4], fields[5], fields[6], fields[7],
        )
        .to_string()
    }))
}

#[dreamvm_bif_macro::bif(module = "inet", name = "ntoa", arity = 1, cost = 3)]
pub fn bif_ntoa_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let text = match args.with_term_ref(0, ntoa_text) {
        Ok(Ok(text)) => text,
        Ok(Err(failure)) => return raise(call, failure_exception(failure)),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return raise(call, ExceptionSpec::RustPanic),
    };
    match text {
        None => call.return_built(args, &[], error_einval),
        Some(text) => call.return_built(args, &[], move |builder| {
            let mut list = builder.nil()?;
            for byte in text.as_bytes().iter().rev().copied() {
                let head = builder.small(i64::from(byte))?;
                list = builder.cons(head, list)?;
            }
            builder.select(list)
        }),
    }
    .unwrap_or_else(|failure| raise(call, install_exception(failure)))
}

#[cfg(test)]
mod tests {
    use super::parse_ipv4_relaxed;
    use std::net::Ipv4Addr;

    #[test]
    fn relaxed_ipv4_numeric_grammar_matches_pinned_otp() {
        let cases = [
            ("1.2.3.4", [1, 2, 3, 4]),
            ("1.2.3", [1, 2, 0, 3]),
            ("1.2", [1, 0, 0, 2]),
            ("1", [0, 0, 0, 1]),
            ("010.0.0.1", [8, 0, 0, 1]),
            ("10.12345", [10, 0, 48, 57]),
            ("2130706433", [127, 0, 0, 1]),
            ("0x+f.1.2.3", [15, 1, 2, 3]),
        ];
        for (input, octets) in cases {
            assert_eq!(
                parse_ipv4_relaxed(input),
                Some(Ipv4Addr::from(octets)),
                "{input}"
            );
        }
        for input in ["4294967296", "09.0.0.1", "1..2", "0x100000000"] {
            assert_eq!(parse_ipv4_relaxed(input), None, "{input}");
        }
    }

    #[test]
    fn scoped_ipv6_parsing_matches_pinned_otp() {
        use super::parse_ipv6_strict;
        use std::net::Ipv6Addr;

        // Valid scoped link-local / multicast addresses
        assert_eq!(
            parse_ipv6_strict("fe80::1%eth0"),
            Some(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1))
        );
        assert_eq!(
            parse_ipv6_strict("fe80::1%"),
            Some(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1))
        );
        assert_eq!(
            parse_ipv6_strict("fe80::1%0"),
            Some(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1))
        );
        assert_eq!(
            parse_ipv6_strict("fe80::1%09"),
            Some(Ipv6Addr::new(0xfe80, 9, 0, 0, 0, 0, 0, 1))
        );
        assert_eq!(
            parse_ipv6_strict("fe80::1%65536"),
            Some(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1))
        );
        assert_eq!(
            parse_ipv6_strict("ff02::1%01"),
            Some(Ipv6Addr::new(0xff02, 1, 0, 0, 0, 0, 0, 1))
        );
        assert_eq!(
            parse_ipv6_strict("fe80:0:1:2:3:4:5:6%02"),
            Some(Ipv6Addr::new(0xfe80, 2, 1, 2, 3, 4, 5, 6))
        );

        // Rejections per OTP inet_parse rules
        assert_eq!(parse_ipv6_strict("fe80::1%065536"), None);
        assert_eq!(parse_ipv6_strict("fe80::1%0x"), None);
        assert_eq!(parse_ipv6_strict("fe80:1::1%01"), None);
        assert_eq!(parse_ipv6_strict("2001:db8::1%01"), None);
        assert_eq!(parse_ipv6_strict("fe80::1.2.3.4%01"), None);

        // Unscoped addresses match standard Ipv6Addr
        assert_eq!(
            parse_ipv6_strict("fe80::1"),
            Some(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1))
        );
        assert_eq!(
            parse_ipv6_strict("::1"),
            Some(Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 1))
        );
    }
}
