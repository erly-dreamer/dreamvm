//! Pure IP-address string parsers matching OTP `inet_parse`.

use std::net::Ipv4Addr;
#[cfg(test)]
use std::net::Ipv6Addr;

/// Parse an IPv4 literal in OTP's *non-strict* grammar (`inet_parse:ipv4_addr/1`).
pub(crate) fn parse_ipv4_relaxed(s: &str) -> Option<Ipv4Addr> {
    let (fields, count) = ipv4_fields(s.as_bytes())?;
    match fields[..count] {
        [d] if d < (1 << 32) => Some(Ipv4Addr::from((d as u32).to_be_bytes())),
        [d1, d] if d < (1 << 24) && d1 < 256 => {
            let b = (d as u32).to_be_bytes();
            Some(Ipv4Addr::new(d1 as u8, b[1], b[2], b[3]))
        }
        [d1, d2, d] if d < (1 << 16) && (d1 | d2) < 256 => {
            let b = (d as u16).to_be_bytes();
            Some(Ipv4Addr::new(d1 as u8, d2 as u8, b[0], b[1]))
        }
        [d1, d2, d3, d4] if (d1 | d2 | d3 | d4) < 256 => {
            Some(Ipv4Addr::new(d1 as u8, d2 as u8, d3 as u8, d4 as u8))
        }
        _ => None,
    }
}

fn ipv4_fields(mut cs: &[u8]) -> Option<([i64; 4], usize)> {
    let mut fields = [0i64; 4];
    let mut count = 0;
    loop {
        if !cs.is_empty() && count == 4 {
            return None;
        }
        let (rest, seed_len, base, budget) = if let Some(rest) = strip_hex_prefix(cs) {
            (strip0(rest), 0, 16, 8)
        } else if let Some(rest) = cs.strip_prefix(b"0") {
            (strip0(rest), 1, 8, 11)
        } else {
            (cs, 0, 10, 10)
        };
        let (value, tail) = ipv4_field(rest, budget, seed_len, base)?;
        fields[count] = value;
        count += 1;
        match tail {
            [] => return Some((fields, count)),
            [b'.', more @ ..] if !more.is_empty() => cs = more,
            _ => return None,
        }
    }
}

fn ipv4_field(cs: &[u8], mut budget: usize, seed_len: usize, base: u32) -> Option<(i64, &[u8])> {
    let mut digits = [0u8; 12];
    let mut digits_len = 0;
    if seed_len > 0 {
        digits[0] = b'0';
        digits_len = 1;
    }
    let mut i = 0;
    loop {
        if i == cs.len() || cs[i] == b'.' {
            return Some((list_to_integer(&digits[..digits_len], base)?, &cs[i..]));
        }
        if cs[i] == b'0' && digits_len == 0 {
            return None;
        }
        if budget == 0 || digits_len >= digits.len() {
            return None;
        }
        digits[digits_len] = cs[i];
        digits_len += 1;
        budget -= 1;
        i += 1;
    }
}

fn strip0(cs: &[u8]) -> &[u8] {
    let mut i = 0;
    while i < cs.len() && cs[i] == b'0' {
        i += 1;
    }
    &cs[i..]
}

fn strip_hex_prefix(cs: &[u8]) -> Option<&[u8]> {
    cs.strip_prefix(b"0x").or_else(|| cs.strip_prefix(b"0X"))
}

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

#[cfg(test)]
fn parse_ipv6_strict(text: &str) -> Option<Ipv6Addr> {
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

#[cfg(test)]
mod tests {
    use super::{parse_ipv4_relaxed, parse_ipv6_strict};
    use std::net::{Ipv4Addr, Ipv6Addr};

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
        assert_eq!(parse_ipv6_strict("fe80::1%065536"), None);
        assert_eq!(parse_ipv6_strict("fe80::1%0x"), None);
        assert_eq!(parse_ipv6_strict("fe80:1::1%01"), None);
        assert_eq!(parse_ipv6_strict("2001:db8::1%01"), None);
        assert_eq!(parse_ipv6_strict("fe80::1.2.3.4%01"), None);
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
