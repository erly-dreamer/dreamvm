use erly_etf::io_lib::{
    format, format_chardata, format_with_node_channels, write, write_limited, write_unicode,
};
use erly_etf::{BitBinary, EtfFloat, Term};

fn f(v: f64) -> Term {
    Term::Float(EtfFloat::try_from(v).unwrap())
}
fn i(v: i32) -> Term {
    Term::Integer(v)
}
fn pow2_bigint(bit: usize, sign: erly_etf::Sign) -> Term {
    let mut digits = vec![0; bit / 8 + 1];
    digits[bit / 8] = 1 << (bit % 8);
    Term::BigInt(erly_etf::BigInt { sign, digits })
}
fn raw_bigint(digits: Vec<u8>, sign: erly_etf::Sign) -> Term {
    Term::BigInt(erly_etf::BigInt { sign, digits })
}
fn atom(s: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
}

/// Smoke test over the shortest-round-trip float path. The authority for
/// these values is the differential oracle -- every value here also appears
/// in `tests/fixtures/io_lib_oracle.toml` as a `~w` entry, alongside the
/// notation boundaries and the subnormal/finite extremes this list does not
/// reach. Keep it as the fast signal when a float change breaks something
/// obvious; do not treat it as the coverage.
#[test]
fn floats_shortest() {
    for (v, want) in [
        (0.0, "0.0"),
        (1.0, "1.0"),
        (2.75, "2.75"),
        (-2.5, "-2.5"),
        (1.0e10, "1.0e10"),
        (1.5e-10, "1.5e-10"),
        (100000.0, "1.0e5"),
        (0.1, "0.1"),
        (123456789.0, "123456789.0"),
        (0.0001, "0.0001"),
        (1.0e15, "1.0e15"),
        (123456789012345.0, "123456789012345.0"),
        (12345678901234567.0, "1.2345678901234568e16"),
    ] {
        assert_eq!(write(&f(v)), want, "value {v}");
    }
}

#[test]
fn float_e_f_g() {
    assert_eq!(format("~e", &[f(2.75)]).unwrap(), "2.75000e+0");
    assert_eq!(format("~f", &[f(2.75)]).unwrap(), "2.750000");
    assert_eq!(format("~g", &[f(2.75)]).unwrap(), "2.75000");
    assert_eq!(format("~.2f", &[f(2.755)]).unwrap(), "2.75");
    assert_eq!(format("~e", &[f(0.0)]).unwrap(), "0.00000e+0");
}

#[test]
fn integers_and_radix() {
    assert_eq!(format("~w", &[i(-42)]).unwrap(), "-42");
    assert_eq!(format("~.16b", &[i(255)]).unwrap(), "ff");
    assert_eq!(format("~.16B", &[i(255)]).unwrap(), "FF");
    assert_eq!(format("~.2b", &[i(5)]).unwrap(), "101");
    assert_eq!(format("~.16#", &[i(255)]).unwrap(), "16#FF");
    assert_eq!(format("~.16+", &[i(255)]).unwrap(), "16#ff");
}

#[test]
fn strings_and_fields() {
    assert_eq!(format("~s", &[atom("hello")]).unwrap(), "hello");
    assert_eq!(format("~10s", &[atom("hi")]).unwrap(), "        hi");
    assert_eq!(format("~-10s", &[atom("hi")]).unwrap(), "hi        ");
    assert_eq!(
        format("~5..*s", &[i('x' as i32), atom("ab")]).unwrap(),
        "xxxab"
    );
    assert_eq!(format("~c", &[i(65)]).unwrap(), "A");
    assert_eq!(format("~3c", &[i(65)]).unwrap(), "AAA");
    assert_eq!(format("~~", &[]).unwrap(), "~");
    assert_eq!(format("~n", &[]).unwrap(), "\n");
}

#[test]
fn arbitrary_pad_terms_match_otp_chardata() {
    // `io_lib_format:pad_char/2` accepts the pad argument without type or
    // scalar validation. It is only emitted when the field needs padding.
    assert_eq!(format("~..*w", &[atom("foo"), i(42)]).unwrap(), "42");
    for unused in [i(0x110000), i(-1), i(0xD800)] {
        assert_eq!(format("~..*w", &[unused, i(42)]).unwrap(), "42");
    }

    let binary_pad = Term::Binary(b"xy".to_vec());
    assert_eq!(
        format("~5..*w", &[binary_pad.clone(), i(42)]).unwrap(),
        "xyxyxy42"
    );
    assert_eq!(
        format_chardata("~5..*w", &[binary_pad.clone(), i(42)]).unwrap(),
        list(vec![
            binary_pad.clone(),
            binary_pad.clone(),
            binary_pad,
            Term::SmallInteger(b'4'),
            Term::SmallInteger(b'2'),
        ])
    );

    let atom_pad = atom("foo");
    assert_eq!(
        format_chardata("~5..*w", &[atom_pad.clone(), i(42)]).unwrap(),
        list(vec![
            atom_pad.clone(),
            atom_pad.clone(),
            atom_pad.clone(),
            Term::SmallInteger(b'4'),
            Term::SmallInteger(b'2'),
        ])
    );
    assert!(matches!(
        format("~5..*w", &[atom_pad.clone(), i(42)]),
        Err(erly_etf::io_lib::IoLibError::InvalidOutputChardata { value }) if value == atom_pad
    ));

    let nonscalar = i(0x110000);
    assert_eq!(
        format_chardata("~5..*w", &[nonscalar.clone(), i(42)]).unwrap(),
        list(vec![
            nonscalar.clone(),
            nonscalar.clone(),
            nonscalar,
            Term::SmallInteger(b'4'),
            Term::SmallInteger(b'2'),
        ])
    );

    let list_pad = list(vec![si(b'x'), list(vec![si(b'y')])]);
    assert_eq!(
        format_chardata("~5..*w", &[list_pad, i(42)]).unwrap(),
        list(vec![
            si(b'x'),
            si(b'y'),
            si(b'x'),
            si(b'y'),
            si(b'x'),
            si(b'y'),
            si(b'4'),
            si(b'2'),
        ])
    );
    assert_eq!(
        format_chardata("~5..*w", &[Term::Nil, i(42)]).unwrap(),
        list(vec![si(b'4'), si(b'2')]),
        "empty-list pad elements disappear under lists:flatten"
    );

    // A pad list of 1,024 empty lists flattens element by element: no
    // character comes out of the pad, so only the field body survives.
    let empty_list_pad = list(vec![Term::Nil; 1_024]);
    assert_eq!(
        format_chardata("~2..*w", &[empty_list_pad, i(1)]).unwrap(),
        list(vec![si(b'1')]),
    );

    // A right-nested pad like `[x | [y | []]]` carries its continuation
    // in tail position; the flattener adopts the tail list after the
    // elements and renders `[x, y]` per pad.
    let right_nested = Term::List {
        elements: vec![si(b'x')],
        tail: Box::new(list(vec![si(b'y')])),
    };
    assert_eq!(
        format_chardata("~3..*w", &[right_nested, i(1)]).unwrap(),
        list(vec![si(b'x'), si(b'y'), si(b'x'), si(b'y'), si(b'1')]),
    );

    let deep_pad = nest_chardata(si(b'x'), 50_000);
    assert_eq!(
        format_chardata("~3..*w", &[deep_pad, i(42)]).unwrap(),
        list(vec![si(b'x'), si(b'4'), si(b'2')])
    );
    let improper_pad = Term::List {
        elements: vec![si(b'x')],
        tail: Box::new(atom("bad_tail")),
    };
    assert!(matches!(
        format_chardata("~3..*w", &[improper_pad, i(42)]),
        Err(erly_etf::io_lib::IoLibError::InvalidOutputChardata { value })
            if value == atom("bad_tail")
    ));
}

#[test]
fn unicode_char_control_preserves_io_lib_chardata() {
    // OTP's io_lib_format:char/5 returns [C] without validating that C is a
    // Unicode scalar. The unicode io device performs that validation later.
    // Preserve those integers in the chardata surface: replacing them with
    // U+FFFD would turn a device-side badarg into successful output.
    let args = [i(-1), i(0), i(0xD7FF), i(0xD800), i(0x10FFFF), i(0x110000)];
    assert_eq!(
        format_chardata("A~tc~tc~tc~tc~tc~tcZ", &args).unwrap(),
        list(vec![
            Term::SmallInteger(b'A'),
            i(-1),
            i(0),
            i(0xD7FF),
            i(0xD800),
            i(0x10FFFF),
            i(0x110000),
            Term::SmallInteger(b'Z'),
        ])
    );

    for invalid in [-1, 0xD800, 0x110000] {
        assert!(
            matches!(
                format("~tc", &[i(invalid)]),
                Err(erly_etf::io_lib::IoLibError::InvalidUnicodeCodepoint { value })
                    if value == i(invalid)
            ),
            "the String convenience surface must reject invalid scalar {invalid}"
        );
    }
    for valid in [0, 0xD7FF, 0xE000, 0x10FFFF] {
        let rendered = format("~tc", &[i(valid)])
            .unwrap_or_else(|e| panic!("valid scalar boundary {valid} must still render: {e}"));
        assert_eq!(
            rendered,
            char::from_u32(u32::try_from(valid).unwrap())
                .unwrap()
                .to_string(),
            "~tc must render the exact character for a valid scalar boundary"
        );
    }

    for huge in [
        pow2_bigint(100, erly_etf::Sign::Positive),
        pow2_bigint(100, erly_etf::Sign::Negative),
    ] {
        assert_eq!(
            format_chardata("~tc", std::slice::from_ref(&huge)).unwrap(),
            list(vec![huge.clone()]),
            "io_lib chardata must preserve arbitrary-precision integers"
        );
        assert!(
            matches!(
                format("~tc", std::slice::from_ref(&huge)),
                Err(erly_etf::io_lib::IoLibError::InvalidUnicodeCodepoint { value })
                    if value == huge
            ),
            "the String surface must classify an arbitrary-precision integer as a non-scalar"
        );
    }

    let extreme_integers = [
        pow2_bigint(127, erly_etf::Sign::Positive),
        pow2_bigint(127, erly_etf::Sign::Negative),
        raw_bigint(vec![0xFF; 16], erly_etf::Sign::Positive),
        raw_bigint(vec![0xFF; 16], erly_etf::Sign::Negative),
    ];
    for huge in extreme_integers {
        assert_eq!(
            format_chardata("~tc", std::slice::from_ref(&huge)).unwrap(),
            list(vec![huge.clone()])
        );
        assert!(matches!(
            format("~tc", std::slice::from_ref(&huge)),
            Err(erly_etf::io_lib::IoLibError::InvalidUnicodeCodepoint { value })
                if value == huge
        ));
    }

    let redundant_a = raw_bigint(vec![b'A', 0, 0, 0, 0], erly_etf::Sign::Positive);
    assert_eq!(
        format("~tc", std::slice::from_ref(&redundant_a)).unwrap(),
        "A"
    );
    assert_eq!(
        format_chardata("~tc", std::slice::from_ref(&redundant_a)).unwrap(),
        list(vec![redundant_a.clone()]),
        "valid scalar conversion must not normalize the chardata term"
    );

    let negative_zero = raw_bigint(vec![0; 20], erly_etf::Sign::Negative);
    assert_eq!(
        format("~tc", std::slice::from_ref(&negative_zero)).unwrap(),
        "\0"
    );
    assert_eq!(
        format_chardata("~tc", std::slice::from_ref(&negative_zero)).unwrap(),
        list(vec![negative_zero])
    );

    let negative_redundant_a = raw_bigint(vec![b'A', 0, 0], erly_etf::Sign::Negative);
    assert!(matches!(
        format("~tc", std::slice::from_ref(&negative_redundant_a)),
        Err(erly_etf::io_lib::IoLibError::InvalidUnicodeCodepoint { value })
            if value == negative_redundant_a
    ));
}

#[test]
fn arbitrary_precision_integer_controls_match_otp() {
    // Captured from pinned OTP's io_lib_format integer/field paths. Data
    // integers are never narrowed to the bounded i64 representation used for
    // widths and depths.
    let cases = [
        (
            pow2_bigint(127, erly_etf::Sign::Positive),
            "170141183460469231731687303715884105728",
            "80000000000000000000000000000000",
            "\0",
        ),
        (
            pow2_bigint(127, erly_etf::Sign::Negative),
            "-170141183460469231731687303715884105728",
            "-80000000000000000000000000000000",
            "\0",
        ),
        (
            raw_bigint(vec![0xFF; 16], erly_etf::Sign::Positive),
            "340282366920938463463374607431768211455",
            "ffffffffffffffffffffffffffffffff",
            "ÿ",
        ),
        (
            raw_bigint(vec![0xFF; 16], erly_etf::Sign::Negative),
            "-340282366920938463463374607431768211455",
            "-ffffffffffffffffffffffffffffffff",
            "\u{1}",
        ),
    ];

    for (value, decimal, lowercase_hex, character) in cases {
        assert_eq!(format("~b", std::slice::from_ref(&value)).unwrap(), decimal);
        assert_eq!(
            format("~.16b", std::slice::from_ref(&value)).unwrap(),
            lowercase_hex
        );
        assert_eq!(
            format("~.16B", std::slice::from_ref(&value)).unwrap(),
            lowercase_hex.to_ascii_uppercase()
        );

        let signed = lowercase_hex.starts_with('-');
        let unsigned_hex = lowercase_hex.strip_prefix('-').unwrap_or(lowercase_hex);
        let expected_prefixed = if signed {
            format!("-0x{unsigned_hex}")
        } else {
            format!("0x{unsigned_hex}")
        };
        assert_eq!(
            format("~.16x", &[value.clone(), atom("0x")]).unwrap(),
            expected_prefixed
        );
        assert_eq!(
            format("~c", std::slice::from_ref(&value)).unwrap(),
            character
        );
    }
}

#[test]
fn literal_unicode_chunks_surround_controls() {
    assert_eq!(
        format("Delta: Δλ🙂; escape: ~~; value: ~w; end: 終", &[i(42)]).unwrap(),
        "Delta: Δλ🙂; escape: ~; value: 42; end: 終"
    );
}

#[test]
fn field_width_and_precision_count_unicode_codepoints() {
    let delta_lambda = Term::List {
        elements: vec![i(916), i(955)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(
        format("~4ts", std::slice::from_ref(&delta_lambda)).unwrap(),
        "  Δλ"
    );
    assert_eq!(
        format("~3.1ts", std::slice::from_ref(&delta_lambda)).unwrap(),
        "  Δ"
    );

    let delta_atom =
        Term::Atom(erly_symbols::Atom::from_utf8("Δ".as_bytes()).expect("valid Unicode atom"));
    // Plain `~w` writes the atom as latin1 text, `'\x{394}'`, which is too
    // wide for six columns; `~tw` writes the character itself. Expected
    // strings are `io_lib:format/2` results on the pinned OTP.
    assert_eq!(
        format("~6w", std::slice::from_ref(&delta_atom)).unwrap(),
        "******"
    );
    assert_eq!(
        format("~12w", std::slice::from_ref(&delta_atom)).unwrap(),
        "   '\\x{394}'"
    );
    assert_eq!(format("~6tw", &[delta_atom]).unwrap(), "   'Δ'");
}

#[test]
fn s_rejects_codepoints_above_255_ts_accepts_them() {
    // OTP's `iolist_to_chars/1` (used by plain `~s`) gates each integer
    // element on `C >= 0, C =< 255` (OTP `io_lib_format.erl:789-793`).
    // A codepoint > 255 in a latin1 `~s` charlist is a `badarg`.
    // `~ts` uses `cdata_to_chars/1` which accepts any non-negative integer.
    let list_with_delta = Term::List {
        elements: vec![i(916)], // U+0394 Greek capital Delta
        tail: Box::new(Term::Nil),
    };
    assert!(
        format("~s", std::slice::from_ref(&list_with_delta)).is_err(),
        "~s with codepoint 916 (> 255) must be badarg (OTP io_lib_format.erl:789)"
    );
    assert_eq!(
        format("~ts", std::slice::from_ref(&list_with_delta)).unwrap(),
        "\u{394}",
        "~ts must accept codepoint 916 as valid unicode"
    );

    // Boundary: 255 is the last valid latin1 codepoint.
    let list_255 = Term::List {
        elements: vec![i(255)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(
        format("~s", std::slice::from_ref(&list_255)).unwrap(),
        "\u{FF}",
        "~s must accept codepoint 255 (the latin1 boundary)"
    );
    assert_eq!(
        format("~ts", std::slice::from_ref(&list_255)).unwrap(),
        "\u{FF}",
        "~ts must accept codepoint 255"
    );
}

#[test]
fn s_decodes_binary_latin1_ts_decodes_unicode() {
    // `<<195, 169>>` is the UTF-8 encoding of 'é' (U+00E9).
    //
    // Plain `~s` routes a binary through OTP's `iolist_to_chars`, whose
    // binary branch is `binary_to_list` -- each byte becomes one char. So the
    // two bytes render as the two latin1 chars U+00C3 ('Ã') and U+00A9 ('©').
    //
    // `~ts` routes through `cdata_to_chars`, whose binary branch is
    // `unicode:characters_to_list` -- the bytes are UTF-8-decoded to 'é'.
    let bin = Term::Binary(vec![195, 169]);
    assert_eq!(
        format("~s", std::slice::from_ref(&bin)).unwrap(),
        "\u{C3}\u{A9}"
    );
    assert_eq!(format("~ts", std::slice::from_ref(&bin)).unwrap(), "é");

    // A `~ts` binary that is not valid UTF-8 falls back to the latin1 byte
    // mapping, matching OTP's `cdata_to_chars` catch clause.
    let invalid = Term::Binary(vec![0xFF]);
    assert_eq!(format("~ts", &[invalid]).unwrap(), "\u{FF}");
}

#[test]
fn write_vs_print() {
    let charlist = Term::List {
        elements: vec![Term::SmallInteger(104), Term::SmallInteger(105)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(
        format("~w", std::slice::from_ref(&charlist)).unwrap(),
        "[104,105]"
    );
    assert_eq!(format("~p", &[charlist]).unwrap(), "\"hi\"");
}

#[test]
fn p_detects_a_string_by_element_value() {
    // `[104,105]` with each element a one-digit SMALL_BIG_EXT, as a peer may
    // encode it. OTP's `binary_to_term/1` reads the values, and
    // `io_lib:format("~p", ...)` then prints "hi" on the pinned OTP.
    let charlist = erly_etf::decode_with_prefix(&[
        131, 108, 0, 0, 0, 2, 110, 1, 0, 104, 110, 2, 0, 105, 0, 106,
    ])
    .unwrap();
    assert_eq!(format("~p", &[charlist]).unwrap(), "\"hi\"");
}

#[test]
fn p_printable_range_is_latin1_by_default() {
    // OTP's `~p` uses the `printable_range` (`+pc`) flag, default `latin1`:
    // `io_lib_pretty::printable_list/4` -> `io_lib:printable_latin1_list/1`.
    // A list is rendered as a string ONLY if every element is printable
    // latin1 (0x20..=0x7E, 0xA0..=0xFF, plus \t\n\v\f\r\b\e). Codepoints
    // above 0xFF stay a plain integer list under `~p`.
    let cp256 = Term::List {
        elements: vec![Term::Integer(256)],
        tail: Box::new(Term::Nil),
    };
    // The over-eager unicode heuristic produced "\x{100}" / "Ā" here.
    assert_eq!(format("~p", &[cp256]).unwrap(), "[256]");

    let combining = Term::List {
        elements: vec![Term::SmallInteger(97), Term::Integer(776)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(format("~p", &[combining]).unwrap(), "[97,776]");

    // Plain ASCII still renders as a string.
    let hello = Term::List {
        elements: "hello".bytes().map(Term::SmallInteger).collect(),
        tail: Box::new(Term::Nil),
    };
    assert_eq!(format("~p", &[hello]).unwrap(), "\"hello\"");

    // Control codes outside the named-escape set are not printable -> list.
    let nul = Term::List {
        elements: vec![Term::SmallInteger(0)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(format("~p", &[nul]).unwrap(), "[0]");
    let us = Term::List {
        elements: vec![Term::SmallInteger(31)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(format("~p", &[us]).unwrap(), "[31]");

    // Named escapes (tab/nl/cr) ARE printable per OTP -> string.
    let escapes = Term::List {
        elements: vec![
            Term::SmallInteger(9),
            Term::SmallInteger(10),
            Term::SmallInteger(13),
        ],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(format("~p", &[escapes]).unwrap(), "\"\\t\\n\\r\"");

    // The latin1 high range 0xA0..=0xFF IS printable latin1 -> string.
    let latin1_high = Term::List {
        elements: vec![Term::SmallInteger(160), Term::SmallInteger(255)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(format("~p", &[latin1_high]).unwrap(), "\"\u{a0}\u{ff}\"");
}

#[test]
fn tp_under_default_printable_range_is_also_latin1() {
    // Verified against the pinned OTP: `~tp` formats with `encoding => unicode`,
    // but `io_lib_pretty::printable_list/4`'s unicode clause defers to
    // `io_lib:printable_list/1` -> `io:printable_range/0`, which is `latin1`
    // by default (the `unicode` codepoint range is reached only under
    // `+pc unicode`). So `~tp [256]` prints `[256]`, same as `~p`, out of box.
    let cp256 = || Term::List {
        elements: vec![Term::Integer(256)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(format("~p", &[cp256()]).unwrap(), "[256]");
    assert_eq!(format("~tp", &[cp256()]).unwrap(), "[256]");
}

#[test]
fn error_paths() {
    assert!(matches!(
        format("~w", &[]),
        Err(erly_etf::io_lib::IoLibError::NotEnoughArguments {
            control: 'w',
            supplied: 0
        })
    ));
    assert!(matches!(
        format("hi", &[i(1)]),
        Err(erly_etf::io_lib::IoLibError::TooManyArguments { extra: 1 })
    ));
    assert!(matches!(
        format("~", &[]),
        Err(erly_etf::io_lib::IoLibError::UnterminatedControl { offset: 0 })
    ));
    // Both offset-bearing variants anchor on the `~`, so `&fmt[offset..]`
    // starts at the offending sequence.
    assert!(matches!(
        format("ab~", &[]),
        Err(erly_etf::io_lib::IoLibError::UnterminatedControl { offset: 2 })
    ));
    assert!(matches!(
        format("~z", &[i(1)]),
        Err(erly_etf::io_lib::IoLibError::UnknownControl {
            control: 'z',
            offset: 0
        })
    ));
    // A field width, precision, pad char and modifiers all sit between the
    // `~` and the control char; none of them move the reported offset.
    assert!(matches!(
        format("ab~-5.2.0tlkz", &[i(1)]),
        Err(erly_etf::io_lib::IoLibError::UnknownControl {
            control: 'z',
            offset: 2
        })
    ));
    // A multi-byte literal before the `~`: the offset is a byte offset, so
    // it counts the two bytes of `é`, not one character.
    assert!(matches!(
        format("\u{00E9}~z", &[i(1)]),
        Err(erly_etf::io_lib::IoLibError::UnknownControl {
            control: 'z',
            offset: 2
        })
    ));
}

#[test]
fn malformed_pad_and_extreme_dynamic_fields_are_typed_errors() {
    for result in [
        std::panic::catch_unwind(|| format("~..", &[])),
        std::panic::catch_unwind(|| format_chardata("~..", &[]).map(|_| String::new())),
    ] {
        assert!(result.is_ok(), "a missing second-dot pad must never panic");
        assert!(matches!(
            result.expect("checked"),
            Err(erly_etf::io_lib::IoLibError::UnterminatedControl { offset: 0 })
        ));
    }

    for format_string in ["~*w", "~-*w"] {
        assert!(matches!(
            format(format_string, &[i(i32::MIN), i(42)]),
            Err(erly_etf::io_lib::IoLibError::FieldValueOverflow { .. })
        ));
    }
    for (format_string, value) in [("~*w", i(42)), ("~*c", i('x' as i32)), ("~*n", i(0))] {
        assert!(matches!(
            format(format_string, &[i(i32::MAX), value]),
            Err(erly_etf::io_lib::IoLibError::RenderedOutputLimitExceeded { .. })
        ));
    }
    for format_string in ["~*.*w", "~*.*s"] {
        let value = if format_string.ends_with('s') {
            atom("a")
        } else {
            i(42)
        };
        assert!(matches!(
            format(format_string, &[i(i32::MAX), i(i32::MIN), value.clone()]),
            Err(erly_etf::io_lib::IoLibError::BadPrecision {
                value: value_at_error,
                ..
            }) if value_at_error == i64::from(i32::MIN)
        ));
        assert!(matches!(
            format_chardata(format_string, &[i(i32::MAX), i(i32::MIN), value]),
            Err(erly_etf::io_lib::IoLibError::BadPrecision {
                value: value_at_error,
                ..
            }) if value_at_error == i64::from(i32::MIN)
        ));
    }
}

#[test]
fn ignored_i_and_n_fields_accept_arbitrary_integer_metadata() {
    let positive = pow2_bigint(100, erly_etf::Sign::Positive);
    let negative = pow2_bigint(100, erly_etf::Sign::Negative);
    for huge in [positive, negative] {
        assert_eq!(format("~*i", &[huge.clone(), i(42)]).unwrap(), "");
        assert_eq!(format("~-*i", &[huge.clone(), i(42)]).unwrap(), "");
        assert_eq!(format("~.*i", &[huge.clone(), i(42)]).unwrap(), "");
        assert_eq!(format("~.*n", std::slice::from_ref(&huge)).unwrap(), "\n");
        assert_eq!(format("~*.*i", &[huge.clone(), huge, i(42)]).unwrap(), "");
    }
    assert_eq!(format("~*i", &[i(i32::MIN), i(42)]).unwrap(), "");

    for format_string in ["~*i", "~.*i", "~.*n"] {
        assert!(matches!(
            format(format_string, &[atom("not_integer"), i(42)]),
            Err(erly_etf::io_lib::IoLibError::BadModifierArgument { .. })
        ));
    }
}

#[test]
fn negative_dynamic_precision_is_rejected_on_both_formatter_surfaces() {
    for (format_string, mut args) in [
        ("~.*s", vec![i(-1), atom("a")]),
        ("~.*c", vec![i(-1), i('a' as i32)]),
        ("~.*~", vec![i(-1)]),
        ("~.*w", vec![i(-1), i(42)]),
    ] {
        assert!(matches!(
            format(format_string, &args),
            Err(erly_etf::io_lib::IoLibError::BadPrecision { value: -1, .. })
        ));
        assert!(matches!(
            format_chardata(format_string, &args),
            Err(erly_etf::io_lib::IoLibError::BadPrecision { value: -1, .. })
        ));
        args[0] = i(0);
        assert!(format(format_string, &args).is_ok());
    }
}

#[test]
fn rendered_output_limit_is_cumulative_and_charges_arbitrary_pad_terms() {
    let many_controls = "~1048576c".repeat(17);
    let args = vec![i('x' as i32); 17];
    assert!(matches!(
        format(&many_controls, &args),
        Err(erly_etf::io_lib::IoLibError::RenderedOutputLimitExceeded {
            limit: 16_777_216,
            // 16 controls fit exactly at the limit; the 17th crosses it.
            attempted: 17_825_792, // 17 * 1_048_576
        })
    ));

    let large_pad = Term::Binary(vec![b'x'; 1024]);
    assert!(matches!(
        format_chardata("~16386..*w", &[large_pad, i(42)]),
        Err(erly_etf::io_lib::IoLibError::RenderedOutputLimitExceeded {
            limit: 16_777_216,
            // One charge for the whole pad run: 16_386 - 2 body chars =
            // 16_384 pads, each a 1024-byte binary clone costing 1025
            // units (shape + payload).
            attempted: 16_793_600, // 16_384 * 1025
        })
    ));
    assert_eq!(
        format_chardata("~5..*w", &[Term::Binary(b"xy".to_vec()), i(42)]).unwrap(),
        list(vec![
            Term::Binary(b"xy".to_vec()),
            Term::Binary(b"xy".to_vec()),
            Term::Binary(b"xy".to_vec()),
            si(b'4'),
            si(b'2'),
        ])
    );

    let marker_after_near_limit = format!("~{}c~5.3w", 16_777_213);
    assert!(matches!(
        format(&marker_after_near_limit, &[i('x' as i32), i(12345)]),
        Err(erly_etf::io_lib::IoLibError::RenderedOutputLimitExceeded { .. })
    ));
}

fn si(v: u8) -> Term {
    Term::SmallInteger(v)
}
fn list(elems: Vec<Term>) -> Term {
    Term::List {
        elements: elems,
        tail: Box::new(Term::Nil),
    }
}
fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

#[test]
fn depth_limited_write_and_print() {
    // io_lib:write({1,[2],[3],[4,5],6,7,8,9}, 5) => "{1,[2],[3],[...],...}"
    let t = tuple(vec![
        i(1),
        list(vec![i(2)]),
        list(vec![i(3)]),
        list(vec![i(4), i(5)]),
        i(6),
        i(7),
        i(8),
        i(9),
    ]);
    assert_eq!(
        erly_etf::io_lib::write_limited(&t, 5),
        "{1,[2],[3],[...],...}"
    );

    // ~W / ~P depth 2 of {a,[1,2,3],{b,c}} => "{a,...}"
    let nested = tuple(vec![
        atom("a"),
        list(vec![i(1), i(2), i(3)]),
        tuple(vec![atom("b"), atom("c")]),
    ]);
    assert_eq!(format("~W", &[nested.clone(), i(2)]).unwrap(), "{a,...}");
    assert_eq!(format("~P", &[nested, i(2)]).unwrap(), "{a,...}");

    // io_lib_pretty checks the depth boundary before printable-list/binary
    // detection. Their content first appears at depth 2.
    assert_eq!(
        format("~P", &[list(vec![i(104), i(105)]), i(1)]).unwrap(),
        "[...]"
    );
    assert_eq!(
        format("~P", &[list(vec![i(104), i(105)]), i(2)]).unwrap(),
        "\"hi\""
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"hi".to_vec()), i(1)]).unwrap(),
        "<<...>>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"hi".to_vec()), i(2)]).unwrap(),
        "<<\"hi\">>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"abcd".to_vec()), i(2)]).unwrap(),
        "<<\"abcd\">>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"abcde".to_vec()), i(2)]).unwrap(),
        "<<\"abcd\"...>>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"abcdefgh".to_vec()), i(3)]).unwrap(),
        "<<\"abcdefgh\">>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"abcdefghi".to_vec()), i(3)]).unwrap(),
        "<<\"abcdefgh\"...>>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"abcd\0".to_vec()), i(2)]).unwrap(),
        "<<\"abcd\"...>>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"abc\0e".to_vec()), i(2)]).unwrap(),
        "<<\"abc\"...>>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"\0bcde".to_vec()), i(2)]).unwrap(),
        "<<0,...>>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"abcdefgh\0".to_vec()), i(3)]).unwrap(),
        "<<\"abcdefgh\"...>>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"abcdefg\0i".to_vec()), i(3)]).unwrap(),
        "<<\"abcdefg\"...>>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"ab\0defghi".to_vec()), i(3)]).unwrap(),
        "<<\"ab\"...>>"
    );
    assert_eq!(
        format("~P", &[Term::Binary(b"a\0cdefghi".to_vec()), i(3)]).unwrap(),
        "<<97,0,...>>"
    );

    // Numeric whole- and partial-binary rendering retains the separator
    // preceding an exhaustion ellipsis in both write and pretty modes.
    let whole = Term::Binary(vec![0, 98, 99, 100, 101]);
    for control in ["~W", "~P"] {
        assert_eq!(format(control, &[whole.clone(), i(1)]).unwrap(), "<<...>>");
        assert_eq!(
            format(control, &[whole.clone(), i(2)]).unwrap(),
            "<<0,...>>"
        );
    }
    let whole_and_partial = Term::BitBinary(BitBinary::new(vec![0, 0b0001_0000], 4).unwrap());
    for control in ["~W", "~P"] {
        assert_eq!(
            format(control, &[whole_and_partial.clone(), i(1)]).unwrap(),
            "<<...>>"
        );
        assert_eq!(
            format(control, &[whole_and_partial.clone(), i(2)]).unwrap(),
            "<<0,...>>"
        );
    }
    let partial_only = Term::BitBinary(BitBinary::new(vec![0b0001_0000], 4).unwrap());
    assert_eq!(
        format("~W", &[partial_only.clone(), i(2)]).unwrap(),
        "<<1:4>>"
    );
    assert_eq!(format("~P", &[partial_only, i(2)]).unwrap(), "<<1:4>>");

    // io_lib_pretty checks map exhaustion before the next depth check.
    let one_pair = Term::Map(vec![(atom("a"), i(1))]);
    let two_pairs = Term::Map(vec![(atom("a"), i(1)), (atom("b"), i(2))]);
    assert_eq!(format("~P", &[one_pair.clone(), i(1)]).unwrap(), "#{...}");
    assert_eq!(
        format("~P", &[one_pair.clone(), i(2)]).unwrap(),
        "#{a => 1}"
    );
    assert_eq!(
        format("~P", &[two_pairs.clone(), i(2)]).unwrap(),
        "#{a => 1,...}"
    );
    assert_eq!(
        format("~P", &[two_pairs, i(3)]).unwrap(),
        "#{a => 1,b => 2}"
    );

    // io_lib:write deliberately uses a different map countdown: depth 1
    // hides all pairs and depth 2 includes a trailing ellipsis even when the
    // only pair exhausted the iterator.
    assert_eq!(format("~W", &[one_pair.clone(), i(1)]).unwrap(), "#{}");
    assert_eq!(format("~W", &[one_pair, i(2)]).unwrap(), "#{a => 1,...}");
}

#[test]
fn structural_terms() {
    let m = Term::Map(vec![(atom("a"), i(1)), (atom("b"), i(2))]);
    assert_eq!(format("~w", &[m]).unwrap(), "#{a => 1,b => 2}");
    assert_eq!(
        format("~w", &[tuple(vec![i(1), i(2), i(3)])]).unwrap(),
        "{1,2,3}"
    );
    let improper = Term::List {
        elements: vec![i(1)],
        tail: Box::new(i(2)),
    };
    assert_eq!(format("~w", &[improper]).unwrap(), "[1|2]");
    assert_eq!(
        format("~w", &[atom("hello world")]).unwrap(),
        "'hello world'"
    );
}

#[test]
fn printable_binary() {
    assert_eq!(
        format("~p", &[Term::Binary(b"hi".to_vec())]).unwrap(),
        "<<\"hi\">>"
    );
    assert_eq!(
        format("~p", &[Term::Binary(vec![0, 1])]).unwrap(),
        "<<0,1>>"
    );
    assert_eq!(
        format("~w", &[Term::Binary(vec![1, 2, 255])]).unwrap(),
        "<<1,2,255>>"
    );
}

#[test]
fn p_binary_reads_latin1_bytes_and_tp_binary_reads_utf8() {
    // `io_lib:format/2` on the pinned OTP, default latin1 printable range.
    let utf8 = Term::Binary(vec![195, 169]);
    assert_eq!(
        format("~p", std::slice::from_ref(&utf8)).unwrap(),
        "<<\"Ã©\">>"
    );
    assert_eq!(format("~tp", &[utf8]).unwrap(), "<<\"é\"/utf8>>");
}

#[test]
fn p_with_l_modifier_disables_strings() {
    // ~lp on a charlist keeps it as integers.
    let cl = list(vec![si(104), si(105)]);
    assert_eq!(format("~lp", &[cl]).unwrap(), "[104,105]");
}

#[test]
fn bad_precision_paths() {
    // ~e requires precision >= 2.
    assert!(
        matches!(
            format("~.1e", &[f(1.0)]),
            Err(erly_etf::io_lib::IoLibError::BadPrecision {
                control: 'e',
                value: 1,
                expected: ">= 2",
            })
        ),
        "~.1e should be BadPrecision"
    );
    // ~f requires precision >= 1.
    assert!(
        matches!(
            format("~.0f", &[f(1.0)]),
            Err(erly_etf::io_lib::IoLibError::BadPrecision {
                control: 'f',
                value: 0,
                ..
            })
        ),
        "~.0f should be BadPrecision"
    );
    // ~g requires precision >= 1.
    assert!(
        matches!(
            format("~.0g", &[f(1.0)]),
            Err(erly_etf::io_lib::IoLibError::BadPrecision {
                control: 'g',
                value: 0,
                ..
            })
        ),
        "~.0g should be BadPrecision"
    );
    // ~b radix must be in 2..=36; radix 1 is out of range.
    assert!(
        matches!(
            format("~.1b", &[i(42)]),
            Err(erly_etf::io_lib::IoLibError::BadPrecision {
                control: 'b',
                value: 1,
                ..
            })
        ),
        "~.1b should be BadPrecision"
    );
}

#[test]
fn bad_modifier_argument_path() {
    // ~*s expects an integer as the width arg; supplying an atom triggers
    // BadModifierArgument.
    assert!(
        matches!(
            format("~*s", &[atom("not_an_int"), atom("hello")]),
            Err(erly_etf::io_lib::IoLibError::BadModifierArgument { .. })
        ),
        "~*s with atom width should be BadModifierArgument"
    );
}

#[test]
fn binary_rejected_as_prefix_arg() {
    // OTP's control_small only accepts atoms and deep_char_list for ~x/~X
    // prefix; binaries are rejected as badarg. Mirror that.
    let bin = Term::Binary(b"0x".to_vec());
    assert!(
        matches!(
            format("~.16x", &[i(255), bin.clone()]),
            Err(erly_etf::io_lib::IoLibError::WrongArgumentType { control: 'x', .. })
        ),
        "~x with Binary prefix should be WrongArgumentType"
    );
    assert!(
        matches!(
            format("~.16X", &[i(255), bin]),
            Err(erly_etf::io_lib::IoLibError::WrongArgumentType { control: 'X', .. })
        ),
        "~X with Binary prefix should be WrongArgumentType"
    );
}

#[test]
fn field_value_overflow_paths() {
    // A digit-run value that overflows i32 should surface FieldValueOverflow.
    // i32::MAX = 2147483647; use a value one digit longer.
    assert!(
        matches!(
            format("~21474836470w", &[i(1)]),
            Err(erly_etf::io_lib::IoLibError::FieldValueOverflow {
                control: '*',
                value: 21_474_836_470,
            })
        ),
        "field width overflowing i32 should be FieldValueOverflow on the width position"
    );
    // A digit run too large for i64 has no truthful value to report, so
    // it surfaces the unrepresentable-literal error instead of a
    // placeholder number.
    assert!(
        matches!(
            format("~9223372036854775808s", &[i(1)]),
            Err(erly_etf::io_lib::IoLibError::FieldValueUnrepresentable)
        ),
        "field width overflowing i64 should be FieldValueUnrepresentable"
    );
}

/// Wrap `inner` in `levels` singleton lists: `[[[...inner...]]]`.
fn nest_chardata(inner: Term, levels: usize) -> Term {
    let mut nested = inner;
    for _ in 0..levels {
        nested = Term::List {
            elements: vec![nested],
            tail: Box::new(Term::Nil),
        };
    }
    nested
}

#[test]
fn deeply_nested_chardata_flattens() {
    // `~s` flattening used to cap nesting at 256 levels and reject anything
    // deeper. OTP's `iolist_to_chars` / `cdata_to_chars` impose no depth
    // limit, and nested `io_lib:format` calls produce deep iolists as a
    // matter of course, so the cap rejected ordinary input. The walk now
    // runs on a heap frame stack.
    let deep = nest_chardata(Term::SmallInteger(b'a'), 50_000);

    // A 128 KiB stack: recursion at this depth could not fit.
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || {
            assert_eq!(format("~s", &[deep]).unwrap(), "a");
        })
        .expect("spawn small-stack formatter")
        .join()
        .expect("small-stack formatter completes");
}

#[test]
fn deeply_nested_chardata_still_reports_a_bad_leaf() {
    // Depth does not blunt the type check: a non-chardata leaf at the bottom
    // of a deep nest is still rejected, and with the same error as at
    // depth 1.
    let shallow = nest_chardata(Term::Tuple(vec![]), 1);
    let deep = nest_chardata(Term::Tuple(vec![]), 50_000);
    let shallow_error = format("~s", &[shallow]).expect_err("a tuple is not chardata");
    let deep_error = format("~s", &[deep]).expect_err("a tuple is not chardata at depth either");
    assert!(
        matches!(
            &shallow_error,
            erly_etf::io_lib::IoLibError::WrongArgumentType { control: 's', .. }
        ),
        "shallow bad leaf must be the typed ~s argument error"
    );
    assert!(
        matches!(
            &deep_error,
            erly_etf::io_lib::IoLibError::WrongArgumentType { control: 's', .. }
        ),
        "deep bad leaf must be the typed ~s argument error"
    );
    assert_eq!(shallow_error.to_string(), deep_error.to_string());
}

#[test]
fn a_long_improper_chardata_chain_flattens() {
    // Right-nested improper tails (`[$a|[$b|[$c|...]]]`) are what an iolist
    // built by repeated consing looks like. The tail is visited after its
    // frame is popped, so this walks in constant frame-stack space.
    let mut chain = Term::Nil;
    for _ in 0..50_000 {
        chain = Term::List {
            elements: vec![Term::SmallInteger(b'a')],
            tail: Box::new(chain),
        };
    }
    assert_eq!(format("~s", &[chain]).unwrap(), "a".repeat(50_000));
}

#[test]
fn non_finite_floats_cannot_reach_the_renderer() {
    // The float write path (fwrite_g_shortest / float_data) asserts finiteness
    // and relies on `{:e}` carrying an exponent. That invariant is upheld at
    // the erly-etf boundary, not inside io-lib: a `Term::Float` can only carry
    // a finite value. This test pins that guarantee so the renderer's
    // debug_assert / .expect can never be a reachable release-build panic.
    //
    // OTP behaves identically: `binary_to_term` raises `badarg` on non-finite
    // float bytes, so a non-finite float never enters an OTP term graph either.
    // Rendering "nan"/"inf" would therefore be OTP-unfaithful fabrication.

    // 1. The only public EtfFloat constructor rejects NaN/Infinity.
    assert!(EtfFloat::try_from(f64::NAN).is_err());
    assert!(EtfFloat::try_from(f64::INFINITY).is_err());
    assert!(EtfFloat::try_from(f64::NEG_INFINITY).is_err());

    // 2. The ETF decoder rejects non-finite float bytes (NEW_FLOAT_EXT, tag
    //    70). These are the IEEE-754 big-endian bytes for NaN and +Infinity.
    let nan_etf = [131u8, 70, 0x7F, 0xF8, 0, 0, 0, 0, 0, 0];
    let inf_etf = [131u8, 70, 0x7F, 0xF0, 0, 0, 0, 0, 0, 0];
    assert!(
        erly_etf::decode_with_prefix(&nan_etf).is_err(),
        "ETF decode must reject a NaN float"
    );
    assert!(
        erly_etf::decode_with_prefix(&inf_etf).is_err(),
        "ETF decode must reject an Infinity float"
    );

    // 3. Finite floats render through the write path and the `~e`
    //    fixed-precision path without incident. (`~f`/`~g` finite
    //    controls are covered by `float_e_f_g` above.)
    assert_eq!(write(&f(1.5)), "1.5");
    assert_eq!(write(&f(-0.0)), "-0.0");
    assert_eq!(format("~e", &[f(1.5)]).unwrap(), "1.50000e+0");
}

/// Build a non-negative `Term::BigInt` from a value. The erly ETF decoder
/// never normalises a SMALL_BIG/LARGE_BIG term down to `Term::Integer`, so a
/// codepoint that was bignum-encoded on the wire arrives as a `BigInt` even
/// when its magnitude would fit a small int.
fn bigint(mut v: u64) -> Term {
    let mut digits = Vec::new();
    if v == 0 {
        digits.push(0);
    }
    while v > 0 {
        digits.push((v & 0xFF) as u8);
        v >>= 8;
    }
    Term::BigInt(erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits,
    })
}

#[test]
fn chardata_accepts_bigint_codepoint() {
    // OTP's cdata_to_chars accepts any integer codepoint (is_integer/1, no
    // upper bound). A codepoint encoded as a bignum on the wire decodes to a
    // Term::BigInt; erly must accept it like the small-int arm, not reject it.
    // 1024 (U+0400, Cyrillic capital Ie) bignum-encoded.
    let cp = list(vec![bigint(1024)]);
    assert_eq!(format("~ts", &[cp]).unwrap(), "\u{0400}");

    // A bignum that is not a valid Unicode scalar (a surrogate) is rejected,
    // matching the small-int arm's char::from_u32 guard.
    let surrogate = list(vec![bigint(0xD800)]);
    assert!(
        matches!(
            format("~ts", &[surrogate]),
            Err(erly_etf::io_lib::IoLibError::WrongArgumentType { .. })
        ),
        "a bignum surrogate codepoint should be WrongArgumentType"
    );
}

#[test]
fn field_width_below_precision_is_an_error_for_s_c_and_tilde() {
    // OTP's `io_lib_format:string/6` and `char/5` guard their last clause on
    // `F >= P` (OTP 29.0 `io_lib_format.erl:959` and `:1046`) and have no
    // clause for a narrower field, so the call raises `badarg`. `~~` routes
    // through `char/5` too.
    assert!(
        matches!(
            format("~3.5s", &[atom("abcde")]),
            Err(erly_etf::io_lib::IoLibError::FieldWidthBelowPrecision {
                control: 's',
                width: 3,
                precision: 5,
            })
        ),
        "~3.5s must be an error, not a rendered string"
    );
    assert!(
        matches!(
            format("~3.5c", &[i(97)]),
            Err(erly_etf::io_lib::IoLibError::FieldWidthBelowPrecision {
                control: 'c',
                width: 3,
                precision: 5,
            })
        ),
        "~3.5c must be an error, not a rendered string"
    );
    assert!(
        matches!(
            format("~3.5~", &[]),
            Err(erly_etf::io_lib::IoLibError::FieldWidthBelowPrecision { control: '~', .. })
        ),
        "~3.5~ must be an error, not a rendered string"
    );
    // The `-` only sets the adjustment; the width stays below the precision.
    assert!(
        matches!(
            format("~-3.5s", &[atom("abcde")]),
            Err(erly_etf::io_lib::IoLibError::FieldWidthBelowPrecision { control: 's', .. })
        ),
        "~-3.5s must be an error"
    );
    // `*`-supplied width and precision reach the same clause.
    assert!(
        matches!(
            format("~*.*s", &[i(3), i(5), atom("abcde")]),
            Err(erly_etf::io_lib::IoLibError::FieldWidthBelowPrecision { control: 's', .. })
        ),
        "~*.*s with width 3 precision 5 must be an error"
    );

    // Regression guard: the valid neighbours must keep rendering. A field
    // wider than the precision truncates to the precision and right-pads to
    // the field; `F == P` is the clamp clause.
    assert_eq!(format("~5.3s", &[atom("abcde")]).unwrap(), "  abc");
    assert_eq!(format("~5.3c", &[i(97)]).unwrap(), "  aaa");
    assert_eq!(format("~5.3~", &[]).unwrap(), "  ~~~");
    assert_eq!(format("~-5.3s", &[atom("abcde")]).unwrap(), "abc  ");
    assert_eq!(format("~5.5s", &[atom("abcde")]).unwrap(), "abcde");
    assert_eq!(format("~.5s", &[atom("abcde")]).unwrap(), "abcde");
    assert_eq!(format("~.5c", &[i(97)]).unwrap(), "aaaaa");
}

#[test]
fn left_adjusted_newline_field_is_an_error() {
    // `io_lib_format:newline/4` (OTP 29.0 `io_lib_format.erl:1052`) has a
    // `right` clause only, and `field_width/3` (`:259-262`) has already
    // turned the leading `-` into `left` by the time it is called, so
    // `~-5n` raises `badarg`.
    assert!(
        matches!(
            format("~-5n", &[]),
            Err(erly_etf::io_lib::IoLibError::LeftAdjustedNewline)
        ),
        "~-5n must be an error, not five newlines"
    );
    assert!(
        matches!(
            format("~*n", &[i(-5)]),
            Err(erly_etf::io_lib::IoLibError::LeftAdjustedNewline)
        ),
        "~*n with a negative width must be an error"
    );

    // Regression guards. `-0` is not negative, so `field_width/3` classifies
    // it as `right` and the zero-repeat render stands.
    assert_eq!(format("~5n", &[]).unwrap(), "\n\n\n\n\n");
    assert_eq!(format("~n", &[]).unwrap(), "\n");
    assert_eq!(format("~0n", &[]).unwrap(), "");
    assert_eq!(format("~-0n", &[]).unwrap(), "");
    // The precision is ignored by `newline/4`, not rejected.
    assert_eq!(format("~5.3n", &[]).unwrap(), "\n\n\n\n\n");
}

#[test]
fn ports_render_with_two_fields() {
    // OTP prints a port as `#Port<ChannelNo.Number>` -- two fields, both
    // unsigned (`erl_printf_term.c::print_term` PORT_DEF: `port_channel_no`,
    // `.`, `port_number` via PRINT_UWORD64). A local port has channel 0.
    let port = |id: u64, creation: u32| {
        Term::Port(erly_symbols::Port::new(
            erly_symbols::Atom::known("nonode@nohost"),
            id,
            creation,
        ))
    };

    // Local (undistributed) port: creation 0 on the wire, channel 0 in the
    // render. Verified against OTP: `binary_to_term` of a V4_PORT_EXT with
    // node `nonode@nohost`, id 3, creation 0 prints as `#Port<0.3>`.
    assert_eq!(write(&port(3, 0)), "#Port<0.3>");
    assert_eq!(format("~w", &[port(3, 0)]).unwrap(), "#Port<0.3>");
    assert_eq!(format("~p", &[port(3, 0)]).unwrap(), "#Port<0.3>");

    // A port from another node incarnation keeps the creation as the
    // channel-position marker (the true dist index is not sans-io
    // recoverable) -- but the shape stays two-field.
    assert_eq!(write(&port(7, 4)), "#Port<4.7>");

    // The number field is unsigned 64-bit. OTP's own decoder caps a port id
    // at 2^60-1, but `erly_symbols::Port` accepts the full u64 range, and a
    // renderer must never fabricate a negative number out of one.
    assert_eq!(
        write(&port(1_152_921_504_606_846_975, 0)),
        "#Port<0.1152921504606846975>"
    );
    assert_eq!(write(&port(u64::MAX, 0)), "#Port<0.18446744073709551615>");
}

#[test]
fn local_identities_render_with_otp_channels_and_reference_word_order() {
    let node = erly_symbols::Atom::known("nonode@nohost");
    let identities = Term::Tuple(vec![
        Term::Pid(erly_symbols::Pid::new(node.clone(), 7, 0, 0)),
        Term::Port(erly_symbols::Port::new(node.clone(), 8, 0)),
        Term::Reference(erly_symbols::Ref::new(node, 0, &[9, 10, 11]).unwrap()),
    ]);

    assert_eq!(
        format_with_node_channels("~p", &[identities], |node| {
            assert_eq!(node, "nonode@nohost");
            Some(0)
        })
        .unwrap(),
        "{<0.7.0>,#Port<0.8>,#Ref<0.11.10.9>}"
    );
}

#[test]
fn runtime_identity_rendering_rejects_an_unknown_nested_node() {
    let reference = Term::Reference(
        erly_symbols::Ref::new(erly_symbols::Atom::known("remote@host"), 0, &[1]).unwrap(),
    );
    let nested = Term::Tuple(vec![Term::Tuple(vec![reference])]);

    assert_eq!(
        format_with_node_channels("~p", &[nested], |_| None),
        Err(erly_etf::io_lib::IoLibError::MissingIdentityNodeChannel {
            node: "remote@host".to_owned(),
        })
    );
}

#[test]
fn k_modifier_sorts_map_entries_by_key() {
    // The `k` modifier (`maps_order => ordered`) renders a map's entries
    // sorted by exact Erlang key order. Without it the `Term::Map` iteration order
    // is preserved. Keys inserted out of order: integer 3, then 1, then 2.
    let map = Term::Map(vec![
        (i(3), atom("c")),
        (i(1), atom("a")),
        (i(2), atom("b")),
    ]);

    // `~p` without `k`: iteration (insertion) order, unchanged.
    assert_eq!(
        format("~p", std::slice::from_ref(&map)).unwrap(),
        "#{3 => c,1 => a,2 => b}"
    );
    // `~kp`: entries sorted ascending by key term order.
    assert_eq!(
        format("~kp", std::slice::from_ref(&map)).unwrap(),
        "#{1 => a,2 => b,3 => c}"
    );
    // `~w` / `~kw` honour the same modifier.
    assert_eq!(
        format("~w", std::slice::from_ref(&map)).unwrap(),
        "#{3 => c,1 => a,2 => b}"
    );
    assert_eq!(format("~kw", &[map]).unwrap(), "#{1 => a,2 => b,3 => c}");
}

#[test]
fn ordered_map_controls_use_exact_key_order_at_any_depth() {
    let map = Term::Map(vec![(f(1.0), atom("float")), (i(1), atom("integer"))]);
    for control in ["~kw", "~kp", "~kW", "~kP"] {
        let args = if control.ends_with(['W', 'P']) {
            vec![map.clone(), i(10)]
        } else {
            vec![map.clone()]
        };
        assert_eq!(
            format(control, &args).unwrap(),
            "#{1 => integer,1.0 => float}"
        );
    }
}

#[test]
fn string_format_carries_utf8_across_pad_terms() {
    let first = Term::Binary(vec![0xe2]);
    let second = Term::Binary(vec![0x82, 0xac]);
    let x = Term::Binary(b"x".to_vec());
    // Precision zero makes each ~s emit only its pad term.
    let args = [first.clone(), x.clone(), second.clone(), x];
    assert_eq!(format("~1.0.*s~1.0.*s", &args).unwrap(), "\u{20ac}");
    let incomplete = erly_etf::io_lib::IoLibError::InvalidOutputChardata {
        value: first.clone(),
    };
    assert_eq!(format("~1.0.*sX~1.0.*s", &args), Err(incomplete.clone()));
    assert_eq!(format("~1.0.*s", &args[..2]), Err(incomplete));
    assert_eq!(
        format_chardata("~1.0.*s~1.0.*s", &args).unwrap(),
        list(vec![first, second])
    );
}

#[test]
fn float_precision_charges_retained_output_and_keeps_small_field_markers() {
    for control in ['e', 'f', 'g'] {
        let directive = format!("~3.2147483647{control}");
        assert_eq!(format(&directive, &[f(-1.25)]).unwrap(), "***");
    }
    assert!(matches!(
        format("~.2147483647f", &[f(1.0)]),
        Err(erly_etf::io_lib::IoLibError::RenderedOutputLimitExceeded {
            attempted: 2_147_483_649,
            limit: 16_777_216,
        })
    ));
    let padded = format("~.360e", &[f(-1.25)]).unwrap();
    assert_eq!(padded, format!("-1.25{}e+0", "0".repeat(357)));
}

// ---------------------------------------------------------------------------
// Output encoding: the `t` modifier. Each expected string is what
// `io_lib:format/2` returned for the same term on the pinned OTP.
// ---------------------------------------------------------------------------

fn bin(bytes: &[u8]) -> Term {
    Term::Binary(bytes.to_vec())
}

#[test]
fn latin1_output_escapes_atom_characters_above_latin1() {
    let h_bar_a = atom("\u{127}a");
    assert_eq!(write(&h_bar_a), "'\\x{127}a'");
    for (control, expected) in [
        ("~w", "'\\x{127}a'"),
        ("~p", "'\\x{127}a'"),
        ("~tw", "'\u{127}a'"),
        ("~tp", "'\u{127}a'"),
    ] {
        assert_eq!(
            format(control, std::slice::from_ref(&h_bar_a)).unwrap(),
            expected,
            "{control}"
        );
    }
    assert_eq!(format("~w", &[atom("\u{e9}")]).unwrap(), "\u{e9}");
    assert_eq!(format("~w", &[atom("\u{4e2d}")]).unwrap(), "'\\x{4E2D}'");

    let h_bar = atom("\u{127}");
    let map = Term::Map(vec![(
        h_bar.clone(),
        Term::List {
            elements: vec![h_bar.clone()],
            tail: Box::new(Term::Nil),
        },
    )]);
    assert_eq!(
        format("~w", &[map]).unwrap(),
        "#{'\\x{127}' => ['\\x{127}']}"
    );
    assert_eq!(
        format("~tw", &[Term::Tuple(vec![h_bar])]).unwrap(),
        "{'\u{127}'}"
    );
}

#[test]
fn tp_renders_printable_utf8_binaries_as_utf8_text() {
    let hello = bin(b"h\xc3\xa9llo");
    assert_eq!(
        format("~p", std::slice::from_ref(&hello)).unwrap(),
        "<<\"h\u{c3}\u{a9}llo\">>"
    );
    assert_eq!(
        format("~tp", std::slice::from_ref(&hello)).unwrap(),
        "<<\"h\u{e9}llo\"/utf8>>"
    );
    for (term, expected) in [
        (bin(b"abc"), "<<\"abc\">>"),
        // Under the default latin1 range CJK text is not printable.
        (bin(b"\xe4\xb8\xad"), "<<228,184,173>>"),
        (bin(b"a\xe4\xb8\xad"), "<<97,228,184,173>>"),
        // Not UTF-8: OTP reads the bytes as latin1.
        (bin(b"\xff\xfe"), "<<\"\u{ff}\u{fe}\">>"),
        (bin(b"ab\xc3"), "<<\"ab\u{c3}\">>"),
        (bin(b"ab\xc3\x01"), "<<97,98,195,1>>"),
        // UTF-8 with a non-printable character.
        (bin(b"\xc3\xa9\x01"), "<<195,169,1>>"),
        (bin(b"\xc3\xa9\x00"), "<<195,169,0>>"),
    ] {
        assert_eq!(
            format("~tp", std::slice::from_ref(&term)).unwrap(),
            expected,
            "{term:?}"
        );
    }

    for (depth, expected) in [
        (1, "<<...>>"),
        (2, "<<\"h\u{e9}ll\"/utf8...>>"),
        (3, "<<\"h\u{e9}llo\"/utf8>>"),
        (4, "<<\"h\u{e9}llo\"/utf8>>"),
    ] {
        assert_eq!(
            format("~tP", &[hello.clone(), Term::Integer(depth)]).unwrap(),
            expected,
            "depth {depth}"
        );
    }
    // One character past the window decides between the UTF-8 and latin1
    // readings; bytes beyond it are never inspected.
    for (term, expected) in [
        (bin(b"\xc3\xa9abc\xff"), "<<\"\u{c3}\u{a9}ab\"...>>"),
        (bin(b"\xc3\xa9abcd"), "<<\"\u{e9}abc\"/utf8...>>"),
        (bin(b"abcdefgh\xff"), "<<\"abcd\"...>>"),
        (bin(b"\xc3\xa9abcdefgh\xff"), "<<\"\u{e9}abc\"/utf8...>>"),
    ] {
        assert_eq!(
            format("~tP", &[term.clone(), Term::Integer(2)]).unwrap(),
            expected,
            "{term:?}"
        );
    }
    let latin1 = bin(b"\xe9abcdefghij");
    for (depth, expected) in [(2, "<<\"\u{e9}abc\"...>>"), (3, "<<\"\u{e9}abcdefg\"...>>")] {
        assert_eq!(
            format("~tP", &[latin1.clone(), Term::Integer(depth)]).unwrap(),
            expected,
            "depth {depth}"
        );
    }
}

#[test]
fn tp_under_the_unicode_range_renders_cjk_binary_text() {
    // `erl +pc unicode` on the pinned OTP.
    use erly_etf::io_lib::{PrintableRange, format_with_printable_range};
    for (term, expected) in [
        (bin(b"\xe4\xb8\xad"), "<<\"\u{4e2d}\"/utf8>>"),
        (bin(b"a\xe4\xb8\xad"), "<<\"a\u{4e2d}\"/utf8>>"),
        (bin(b"ab\xc3\x01"), "<<97,98,195,1>>"),
    ] {
        assert_eq!(
            format_with_printable_range(
                "~tp",
                std::slice::from_ref(&term),
                PrintableRange::Unicode
            )
            .unwrap(),
            expected,
            "{term:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Native-record depth. Expected strings are `io_lib:format/2` results on the
// pinned OTP for `-record #empty{}.` and `-record #vec{x, y, z}.` in module
// `wprobe`, with `#vec{x = 1, y = {a,b}, z = [1,2,3]}`.
// ---------------------------------------------------------------------------

fn native_record(name: &str, fields: Vec<(&str, Term)>) -> Term {
    let atom = |s: &str| erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap();
    Term::native_record(erly_etf::NativeRecord {
        module: atom("wprobe"),
        name: atom(name),
        is_exported: false,
        fields: fields.into_iter().map(|(f, v)| (atom(f), v)).collect(),
    })
}

#[test]
fn native_record_fields_count_down_the_depth() {
    let empty = native_record("empty", vec![]);
    let vec_record = native_record(
        "vec",
        vec![
            ("x", Term::SmallInteger(1)),
            ("y", Term::Tuple(vec![atom("a"), atom("b")])),
            (
                "z",
                Term::List {
                    elements: vec![
                        Term::SmallInteger(1),
                        Term::SmallInteger(2),
                        Term::SmallInteger(3),
                    ],
                    tail: Box::new(Term::Nil),
                },
            ),
        ],
    );
    for depth in 1..=5 {
        for control in ["~W", "~P"] {
            assert_eq!(
                format(control, &[empty.clone(), Term::Integer(depth)]).unwrap(),
                "#wprobe:empty{}",
                "{control} depth {depth}"
            );
        }
    }
    for (depth, write, print) in [
        (1, "#wprobe:vec{...}", "#wprobe:vec{...}"),
        (2, "#wprobe:vec{x = 1,...}", "#wprobe:vec{...}"),
        (
            3,
            "#wprobe:vec{x = 1,y = {...},...}",
            "#wprobe:vec{x = 1,...}",
        ),
        (
            4,
            "#wprobe:vec{x = 1,y = {a,...},z = [...]}",
            "#wprobe:vec{x = 1,y = {...},...}",
        ),
        (
            5,
            "#wprobe:vec{x = 1,y = {a,b},z = [1|...]}",
            "#wprobe:vec{x = 1,y = {a,...},z = [...]}",
        ),
    ] {
        let args = [vec_record.clone(), Term::Integer(depth)];
        assert_eq!(format("~W", &args).unwrap(), write, "~W depth {depth}");
        assert_eq!(format("~P", &args).unwrap(), print, "~P depth {depth}");
    }
}

#[test]
fn the_most_negative_depth_writes_binaries_unlimited() {
    // `io_lib:write/2` with depth -2147483648 on the pinned OTP.
    let bits = Term::BitBinary(BitBinary::new(vec![1, 0b0010_0000], 3).unwrap());
    assert_eq!(write_limited(&bin(&[1]), i32::MIN), "<<1>>");
    assert_eq!(write_limited(&bin(&[1, 2, 3]), i32::MIN), "<<1,2,3>>");
    assert_eq!(write_limited(&bits, i32::MIN), "<<1,1:3>>");
}

#[test]
fn write_unicode_is_the_tw_form() {
    // `io_lib:write(T, [{encoding, unicode}])` on the pinned OTP.
    let h_bar_a = atom("\u{127}a");
    assert_eq!(write_unicode(&h_bar_a), "'\u{127}a'");
    assert_eq!(
        write_unicode(&Term::Tuple(vec![h_bar_a.clone(), bin(b"\xc3\xa9")])),
        "{'\u{127}a',<<195,169>>}"
    );
}
