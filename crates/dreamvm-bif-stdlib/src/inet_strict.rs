//! `inet_parse:ipv4strict_address/1` and `ipv6strict_address/1` over a character list.
//!
//! The pinned OTP accepts a wider lexical set than `std::net`: an IPv4 field is
//! up to three characters read by `list_to_integer/1` (so `+1` and `-0` pass,
//! `0` only stands alone), and an IPv6 address may end in a `%` scope id for
//! `fe80`/`ff02` prefixes, which replaces the second group. Characters are
//! bytes; anything that is not ASCII arrives as [`INVALID`], which no rule
//! accepts.

/// Stands for a list element that is not an ASCII character.
pub(crate) const INVALID: u8 = 0xFF;

/// `list_to_integer/1` over at most three characters; `None` where it raises
/// `badarg` or the value is negative (`ipv4_field/2`).
fn decimal_field(field: &[u8]) -> Option<u16> {
    let digits = match field {
        [b'+', rest @ ..] => rest,
        [b'-', rest @ ..] => rest,
        all => all,
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value = digits
        .iter()
        .fold(0u16, |acc, d| acc * 10 + u16::from(d - b'0'));
    (field[0] != b'-' || value == 0).then_some(value)
}

/// `ipv4strict_addr/1`: four `.`-separated fields below 256.
pub(crate) fn ipv4_strict(mut chars: &[u8]) -> Option<[u8; 4]> {
    let mut octets = [0u8; 4];
    for (index, octet) in octets.iter_mut().enumerate() {
        // `"0"` and `"0."` are the only spellings of a leading zero.
        let (value, rest, last) = if chars == b"0" {
            (0, &[][..], true)
        } else if let Some(rest) = chars.strip_prefix(b"0.") {
            (0, rest, false)
        } else {
            let end = chars.iter().position(|&c| c == b'.').unwrap_or(chars.len());
            if end > 3 || chars.first() == Some(&b'0') {
                return None;
            }
            let value = decimal_field(&chars[..end])?;
            match &chars[end..] {
                [] => (value, &[][..], true),
                [b'.', rest @ ..] if !rest.is_empty() => (value, rest, false),
                _ => return None,
            }
        };
        *octet = u8::try_from(value).ok()?;
        if last {
            return (index == 3).then_some(octets);
        }
        chars = rest;
    }
    // Four fields and more text behind them.
    None
}

/// One to four hex digits and the text behind them (`hex/1`).
fn hex_group(chars: &[u8]) -> Option<(u16, &[u8])> {
    let len = chars
        .iter()
        .take(4)
        .take_while(|c| c.is_ascii_hexdigit())
        .count();
    if len == 0 {
        return None;
    }
    let value = chars[..len].iter().fold(0u16, |acc, &digit| {
        let digit = char::from(digit).to_digit(16).unwrap_or(0) as u16;
        acc * 16 + digit
    });
    Some((value, &chars[len..]))
}

/// The scope id of `…%scope` (`ipv6_addr_scope/5`): empty and names are `0`,
/// `0` followed by decimal digits is that number.
fn scope_id(scope: &[u8]) -> Option<u16> {
    let Some((b'0', digits)) = scope.split_first() else {
        return Some(0);
    };
    digits.iter().try_fold(0u16, |acc, &digit| {
        if !digit.is_ascii_digit() {
            return None;
        }
        u16::try_from(u32::from(acc) * 10 + u32::from(digit - b'0')).ok()
    })
}

/// The address a `%scope` suffix completes: only `fe80` and `ff02` prefixes
/// take one, and it replaces their (zero) second group.
fn with_scope(mut groups: [u16; 8], scope: &[u8]) -> Option<[u16; 8]> {
    let scope = scope_id(scope)?;
    if !matches!(groups[0], 0xfe80 | 0xff02) || groups[1] != 0 {
        return None;
    }
    groups[1] = scope;
    Some(groups)
}

/// `head`, zeros for the `::` gap, then `tail`, with an optional scope applied.
fn assemble(head: &[u16], tail: &[u16], scope: Option<&[u8]>) -> Option<[u16; 8]> {
    let mut groups = [0u16; 8];
    groups[..head.len()].copy_from_slice(head);
    groups[8 - tail.len()..].copy_from_slice(tail);
    match scope {
        Some(scope) => with_scope(groups, scope),
        None => Some(groups),
    }
}

/// The two groups of a dotted tail, whose first field is the hex run `rest`
/// begins with (`ipv4strict_addr(Cs0 ++ Cs1)`).
fn embedded_ipv4(rest: &[u8]) -> Option<[u16; 2]> {
    let [a, b, c, d] = ipv4_strict(rest)?;
    Some([u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])])
}

/// `ipv6_addr/1`: RFC 4291 text, with `::`, a dotted IPv4 tail and a scope.
///
/// `n` counts the groups before the one just read. Before `::` the address
/// may run to eight groups; after it, seven at most (the gap holds one).
pub(crate) fn ipv6_strict(chars: &[u8]) -> Option<[u16; 8]> {
    if chars == b"::" {
        return Some([0; 8]);
    }
    let (mut gap, mut rest) = match chars.strip_prefix(b"::") {
        Some(rest) => (true, rest),
        None => (false, chars),
    };
    let mut head: Vec<u16> = Vec::with_capacity(8);
    let mut tail: Vec<u16> = Vec::with_capacity(8);
    loop {
        let (group, after) = hex_group(rest)?;
        let n = head.len() + tail.len();
        if gap {
            match after {
                [b'%', scope @ ..] if n <= 6 => {
                    tail.push(group);
                    return assemble(&head, &tail, Some(scope));
                }
                [] if n <= 6 => {
                    tail.push(group);
                    return assemble(&head, &tail, None);
                }
                [b':', next @ ..] if n <= 5 => {
                    tail.push(group);
                    rest = next;
                }
                [b'.', ..] if n <= 5 => {
                    tail.extend(embedded_ipv4(rest)?);
                    return assemble(&head, &tail, None);
                }
                _ => return None,
            }
        } else {
            match after {
                [b'%', scope @ ..] if n == 7 => {
                    head.push(group);
                    return assemble(&head, &tail, Some(scope));
                }
                [] if n == 7 => {
                    head.push(group);
                    return assemble(&head, &tail, None);
                }
                [b':', b':', b'%', scope @ ..] if n <= 6 => {
                    head.push(group);
                    return assemble(&head, &tail, Some(scope));
                }
                [b':', b':'] if n <= 6 => {
                    head.push(group);
                    return assemble(&head, &tail, None);
                }
                [b':', b':', next @ ..] if n <= 5 => {
                    head.push(group);
                    gap = true;
                    rest = next;
                }
                [b':', next @ ..] if n <= 6 => {
                    head.push(group);
                    rest = next;
                }
                [b'.', ..] if n == 6 => {
                    head.extend(embedded_ipv4(rest)?);
                    return assemble(&head, &tail, None);
                }
                _ => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every row is what the pinned OTP's `inet_parse:ipv4strict_address/1` returns.
    #[test]
    fn ipv4_follows_the_list_to_integer_field_grammar() {
        let cases: [(&[u8], Option<[u8; 4]>); 17] = [
            (b"1.2.3.4", Some([1, 2, 3, 4])),
            (b"0.0.0.0", Some([0; 4])),
            (b"255.255.255.255", Some([255; 4])),
            (b"+1.+2.+3.+4", Some([1, 2, 3, 4])),
            (b"-0.0.0.0", Some([0; 4])),
            (b"+0.1.2.3", Some([0, 1, 2, 3])),
            (b"1.2.3", None),
            (b"1.2.3.4.5", None),
            (b"01.2.3.4", None),
            (b"0.0.0.00", None),
            (b"256.1.1.1", None),
            (b"1.2.3.4.", None),
            (b"1..2.3", None),
            (b"-1.2.3.4", None),
            (b"+255.0.0.1", None),
            (&[b'1', b'.', b'2', b'.', b'3', b'.', INVALID], None),
            (b"", None),
        ];
        for (text, expected) in cases {
            assert_eq!(
                ipv4_strict(text),
                expected,
                "{}",
                String::from_utf8_lossy(text)
            );
        }
    }

    /// Every row is what the pinned OTP's `inet_parse:ipv6strict_address/1` returns.
    #[test]
    fn ipv6_follows_rfc_4291_with_scope_ids() {
        let cases: [(&[u8], Option<[u16; 8]>); 25] = [
            (b"::", Some([0; 8])),
            (b"::1", Some([0, 0, 0, 0, 0, 0, 0, 1])),
            (b"1::", Some([1, 0, 0, 0, 0, 0, 0, 0])),
            (b"1:2:3:4:5:6:7:8", Some([1, 2, 3, 4, 5, 6, 7, 8])),
            (b"1:2:3:4:5:6:7::", Some([1, 2, 3, 4, 5, 6, 7, 0])),
            (b"::2:3:4:5:6:7:8", Some([0, 2, 3, 4, 5, 6, 7, 8])),
            (b"1::8", Some([1, 0, 0, 0, 0, 0, 0, 8])),
            (b"::1.2.3.4", Some([0, 0, 0, 0, 0, 0, 258, 772])),
            (b"1:2:3:4:5:6:1.2.3.4", Some([1, 2, 3, 4, 5, 6, 258, 772])),
            (b"::ffff:+1.2.3.4", None),
            (b"1:2:3:4:5:6:7:8:9", None),
            (b"1::2::3", None),
            (b"12345::", None),
            (b"::0012", Some([0, 0, 0, 0, 0, 0, 0, 18])),
            // A scope replaces the second group, for `fe80` and `ff02` only.
            (b"fe80::1%2", Some([0xfe80, 0, 0, 0, 0, 0, 0, 1])),
            (b"fe80::%0", Some([0xfe80, 0, 0, 0, 0, 0, 0, 0])),
            (b"fe80::%", Some([0xfe80, 0, 0, 0, 0, 0, 0, 0])),
            (b"fe80::1%0123", Some([0xfe80, 123, 0, 0, 0, 0, 0, 1])),
            (
                b"ff02:0:0:0:0:0:0:1%07",
                Some([0xff02, 7, 0, 0, 0, 0, 0, 1]),
            ),
            (b"fe80:0:0:0:0:0:0:1%2", Some([0xfe80, 0, 0, 0, 0, 0, 0, 1])),
            (b"fe80::1%065536", None),
            (b"fe80::1%0x", None),
            (b"fe80:1::1%2", None),
            (b"::1%2", None),
            (b"fe80%0", None),
        ];
        for (text, expected) in cases {
            assert_eq!(
                ipv6_strict(text),
                expected,
                "{}",
                String::from_utf8_lossy(text)
            );
        }
    }
}
