//! `unicode:characters_to_{binary,list}/{1,2,3}` differential oracle (ADR 0008).
//!
//! Drives the chardata conversion surface through DREAM's *production* CallExt
//! dispatch and asserts byte/codepoint-exact equality with pinned OTP 29.0.5.
//! Every expected value below was captured from OTP via `mise exec -- escript`;
//! if DREAM diverges, fix DREAM, not the value.
//!
//! # Why a wrapper module
//!
//! DREAM's native `unicode:characters_to_binary/{2,3}` and
//! `characters_to_list/2` BIFs are the C-BIF equivalents
//! (`erts/emulator/beam/bif.tab` 508-509). They shadow the loaded
//! `unicode.beam` only on the CallExt dispatch path. Calling `unicode:...`
//! *directly* as a `run_scheduled` entry would enter the loaded `unicode.beam`
//! body, whose `/2` clauses are `erlang:nif_error(undef)` stubs, bypassing the
//! native shadowing this oracle exists to test. So every case is driven through
//! `unicode_conv_wrapper:*`, a thin committed fixture that calls `unicode:...`
//! via CallExt.
//!
//! # The UTF-16 / UTF-32 fall-through
//!
//! The C BIF `unicode_characters_to_binary_2` handles only `latin1` / `unicode`
//! / `utf8`; for every other encoding it `BIF_TRAP2`s to the pure-Erlang
//! `unicode:characters_to_binary_int/2` (`erl_unicode.c:953`). DREAM reproduces
//! that gate in the interpreter dispatch: a
//! UTF-16 / UTF-32 encoding skips the native BIF and falls through to the loaded
//! `unicode.beam`, whose `characters_to_binary_int` walks the UTF-16 / UTF-32
//! grammar. This oracle pins both halves: the native utf8/latin1 fast path AND
//! the bytecode fall-through.
//!
//! # The error / incomplete split point
//!
//! `unicode:characters_to_*` returns `{error, EncodedSoFar, Rest}` (3-tuple,
//! NOT an exception) for an ill-formed sequence mid-stream, and
//! `{incomplete, EncodedSoFar, Rest}` for a valid-but-truncated trailing
//! multibyte sequence. The split point (how much got encoded, what the Rest is)
//! must match OTP exactly; a wrong split is a silent BEAM-compat divergence.
//! The UTF-16 / UTF-32 cases below pin those split points.

use dreamvm::Vm;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

// ---------------------------------------------------------------------------
// Fixture boot
// ---------------------------------------------------------------------------

/// Boot a VM with the unicode conversion stack loaded, plus the CallExt
/// wrapper. `unicode.beam` (+ its `lists` / `binary` callees) supplies the
/// pure-Erlang `characters_to_binary_int` the UTF-16 / UTF-32 cases trap into.
fn build_vm() -> Vm {
    let mut vm = Vm::new();
    for name in ["lists", "maps", "binary", "unicode_util", "unicode"] {
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes(name)
            .unwrap_or_else(|| panic!("otp/{name} fixture present"));
        vm.load_bytes(bytes)
            .unwrap_or_else(|e| panic!("otp/{name} must load: {e:?}"));
    }
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("unicode_conv_wrapper"))
        .expect("unicode_conv_wrapper must load");
    vm
}

// ---------------------------------------------------------------------------
// ETF inputs + OTP-shaped structural comparison
// ---------------------------------------------------------------------------

fn atom(s: &str) -> EtfTerm {
    EtfTerm::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

fn bin(bytes: &[u8]) -> EtfTerm {
    EtfTerm::Binary(bytes.to_vec())
}

/// `{utf16 | utf32, big | little}` encoding tuple.
fn enc(tag: &str, end: &str) -> EtfTerm {
    EtfTerm::Tuple(vec![atom(tag), atom(end)])
}

/// Build a proper ETF list from codepoints.
fn cps(slice: &[i64]) -> EtfTerm {
    EtfTerm::List {
        elements: slice
            .iter()
            .map(|&value| EtfTerm::Integer(i32::try_from(value).unwrap()))
            .collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

/// An OTP-shaped expected term: enough to mirror every conversion result
/// (binaries, codepoint lists, the error/incomplete 3-tuples, and the
/// improper-list / nested-list Rest shapes the latin1-out path produces).
#[derive(Debug, Clone, PartialEq, Eq)]
enum E {
    Int(i64),
    Atom(&'static str),
    Bin(Vec<u8>),
    List(Vec<E>),
    Tuple(Vec<E>),
}

/// Render a DREAM term into the `E` shape for an exact structural comparison.
fn to_e(t: &EtfTerm) -> E {
    match t {
        EtfTerm::SmallInteger(n) => E::Int(i64::from(*n)),
        EtfTerm::Integer(n) => E::Int(i64::from(*n)),
        EtfTerm::Atom(a) => match a.as_str() {
            "error" => E::Atom("error"),
            "incomplete" => E::Atom("incomplete"),
            other => panic!("unexpected atom in conversion oracle: {other}"),
        },
        EtfTerm::Binary(b) => E::Bin(b.to_vec()),
        EtfTerm::Nil => E::List(Vec::new()),
        EtfTerm::Tuple(elems) => E::Tuple(elems.iter().map(to_e).collect()),
        EtfTerm::List { elements, tail } => {
            // Walk the (possibly improper) list; an improper tail is appended as
            // its own item so `[<<195>>, [<<98>>]]`-style Rests compare exactly.
            let mut items = elements.iter().map(to_e).collect::<Vec<_>>();
            if !matches!(tail.as_ref(), EtfTerm::Nil) {
                items.push(to_e(tail));
            }
            E::List(items)
        }
        other => panic!("unexpected term shape in conversion oracle: {other:?}"),
    }
}

/// Run `unicode_conv_wrapper:Fun(Args)` through the scheduler and assert the
/// result matches the OTP golden `expected`.
fn assert_conv(vm: &Vm, label: &str, fun: &str, args: &[EtfTerm], expected: E) {
    let got = selected_value::run_etf(vm, "unicode_conv_wrapper", fun, args)
        .unwrap_or_else(|e| panic!("[{label}] {fun} raised (OTP returns a value here): {e:?}"));
    assert_eq!(
        to_e(&selected_value::into_etf(got)),
        expected,
        "[{label}] unicode_conv_wrapper:{fun} diverged from OTP 29.0.5"
    );
}

// Convenience constructors for the `E` literals.
fn elist(items: Vec<E>) -> E {
    E::List(items)
}
fn eints(items: &[i64]) -> E {
    E::List(items.iter().map(|&i| E::Int(i)).collect())
}
fn ebin(b: &[u8]) -> E {
    E::Bin(b.to_vec())
}
fn err(encoded: E, rest: E) -> E {
    E::Tuple(vec![E::Atom("error"), encoded, rest])
}
fn incomplete(encoded: E, rest: E) -> E {
    E::Tuple(vec![E::Atom("incomplete"), encoded, rest])
}

// ===========================================================================
// utf8 / latin1 fast path (native BIF): regression guard
// ===========================================================================

/// Valid UTF-8 round-trips unchanged. OTP: `<<"abc">>`.
#[test]
fn utf8_valid_is_identity() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u8_id",
        "ctb2",
        &[bin(b"abc"), atom("utf8")],
        ebin(b"abc"),
    );
    // IO.puts constructs [Binary, newline]. The singleton-binary shortcut
    // must inspect the following list without consuming its first element.
    for (label, suffix, expected) in [
        (
            "u8_binary_newline",
            EtfTerm::Integer(10),
            b"abc\n".as_slice(),
        ),
        ("u8_binary_nested_newline", cps(&[10]), b"abc\n".as_slice()),
        ("u8_binary_suffix", bin(b"def"), b"abcdef".as_slice()),
    ] {
        assert_conv(
            &vm,
            label,
            "ctb2",
            &[
                EtfTerm::List {
                    elements: vec![bin(b"abc"), suffix],
                    tail: Box::new(EtfTerm::Nil),
                },
                atom("utf8"),
            ],
            ebin(expected),
        );
    }
}

/// Invalid byte after valid prefix: error Rest starts at the bad byte.
/// OTP: `unicode:characters_to_binary(<<"x",255,"y">>, utf8)`
///   -> `{error, <<120>>, <<255,121>>}`.
#[test]
fn utf8_invalid_mid_stream_split() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u8_err",
        "ctb2",
        &[bin(&[b'x', 255, b'y']), atom("utf8")],
        err(ebin(b"x"), ebin(&[255, b'y'])),
    );
}

/// Truncated trailing multibyte -> incomplete.
/// OTP: `unicode:characters_to_binary(<<"abc",195>>, utf8)`
///   -> `{incomplete, <<"abc">>, <<195>>}`.
#[test]
fn utf8_truncated_tail_incomplete() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u8_inc",
        "ctb2",
        &[bin(&[b'a', b'b', b'c', 195]), atom("utf8")],
        incomplete(ebin(b"abc"), ebin(&[195])),
    );
}

/// `characters_to_list/2` error: EncodedSoFar is a LIST.
/// OTP: `unicode:characters_to_list(<<"x",255,"y">>, utf8)`
///   -> `{error, "x", <<255,121>>}`.
#[test]
fn utf8_list_error_encoded_is_list() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u8_list_err",
        "ctl2",
        &[bin(&[b'x', 255, b'y']), atom("utf8")],
        err(eints(&[120]), ebin(&[255, b'y'])),
    );
}

/// latin1 input: every byte is a codepoint, re-encoded to UTF-8.
/// OTP: `unicode:characters_to_binary(<<255,254>>, latin1)` -> `<<195,191,195,190>>`.
#[test]
fn latin1_in_reencodes_utf8() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "l1_in",
        "ctb2",
        &[bin(&[255, 254]), atom("latin1")],
        ebin(&[195, 191, 195, 190]),
    );
}

/// `/3` latin1 OUT over-limit codepoint -> `{error, Latin1SoFar, [[Cp] | Tail]}`.
/// OTP: `unicode:characters_to_binary([104,16#FF,256,105], unicode, latin1)`
///   -> `{error, <<104,255>>, [[256], 105]}`.
#[test]
fn latin1_out_over_limit_split() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "l1_out",
        "ctb3",
        &[cps(&[104, 0xFF, 256, 105]), atom("unicode"), atom("latin1")],
        err(ebin(&[104, 255]), elist(vec![eints(&[256]), E::Int(105)])),
    );
}

// ===========================================================================
// UTF-16: the fall-through path (was badarg before the fix)
// ===========================================================================

/// utf8 -> {utf16,big}. OTP: `unicode:characters_to_binary("abc", utf8, utf16)`
///   -> `<<0,97,0,98,0,99>>`.
#[test]
fn out_utf16_big() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "out_u16be",
        "ctb3",
        &[bin(b"abc"), atom("utf8"), atom("utf16")],
        ebin(&[0, 97, 0, 98, 0, 99]),
    );
}

/// utf8 -> {utf16,little}. OTP -> `<<97,0,98,0,99,0>>`.
#[test]
fn out_utf16_little() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "out_u16le",
        "ctb3",
        &[bin(b"abc"), atom("utf8"), enc("utf16", "little")],
        ebin(&[97, 0, 98, 0, 99, 0]),
    );
}

/// A supplementary-plane codepoint encodes as a UTF-16 surrogate pair.
/// OTP: `unicode:characters_to_binary([16#1F600], utf8, {utf16,big})`
///   -> `<<216,61,222,0>>`.
#[test]
fn out_utf16_surrogate_pair() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "out_u16_supp",
        "ctb3",
        &[cps(&[0x1F600]), atom("utf8"), enc("utf16", "big")],
        ebin(&[216, 61, 222, 0]),
    );
}

/// {utf16,big} -> utf8. OTP: `unicode:characters_to_binary(<<0,97,0,98>>, {utf16,big}, utf8)`
///   -> `<<97,98>>`.
#[test]
fn in_utf16_big_to_utf8() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "in_u16be",
        "ctb3",
        &[bin(&[0, 97, 0, 98]), enc("utf16", "big"), atom("utf8")],
        ebin(&[97, 98]),
    );
}

/// `characters_to_list` from {utf16,big}.
/// OTP: `unicode:characters_to_list(<<0,72,0,105>>, {utf16,big})` -> `[72,105]`.
#[test]
fn list_from_utf16_big() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "ctl_u16be",
        "ctl2",
        &[bin(&[0, 72, 0, 105]), enc("utf16", "big")],
        eints(&[72, 105]),
    );
}

/// `characters_to_binary/2` with a UTF-16 encoding (the `/2` trap).
/// OTP: `unicode:characters_to_binary(<<0,72>>, {utf16,big})` -> `<<72>>`.
#[test]
fn binary_2_utf16_traps_to_bytecode() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "ctb2_u16",
        "ctb2",
        &[bin(&[0, 72]), enc("utf16", "big")],
        ebin(&[72]),
    );
}

/// UTF-16 odd trailing byte -> incomplete, Rest is the dangling byte.
/// OTP: `unicode:characters_to_binary(<<0,72,0>>, {utf16,big}, utf8)`
///   -> `{incomplete, <<72>>, <<0>>}`.
#[test]
fn utf16_odd_byte_incomplete() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u16_odd",
        "ctb3",
        &[bin(&[0, 72, 0]), enc("utf16", "big"), atom("utf8")],
        incomplete(ebin(&[72]), ebin(&[0])),
    );
}

/// UTF-16 lone high surrogate followed by a non-low unit -> error.
/// OTP: `unicode:characters_to_binary(<<16#D8,16#3D,0,72>>, {utf16,big}, utf8)`
///   -> `{error, <<>>, <<216,61,0,72>>}`.
#[test]
fn utf16_lone_high_surrogate_error() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u16_lone_hi",
        "ctb3",
        &[bin(&[0xD8, 0x3D, 0, 72]), enc("utf16", "big"), atom("utf8")],
        err(ebin(&[]), ebin(&[216, 61, 0, 72])),
    );
}

/// UTF-16 lone high surrogate truncated (only the high half) -> incomplete.
/// OTP: `unicode:characters_to_binary(<<16#D8,16#3D>>, {utf16,big}, utf8)`
///   -> `{incomplete, <<>>, <<216,61>>}`.
#[test]
fn utf16_truncated_high_surrogate_incomplete() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u16_trunc_hi",
        "ctb3",
        &[bin(&[0xD8, 0x3D]), enc("utf16", "big"), atom("utf8")],
        incomplete(ebin(&[]), ebin(&[216, 61])),
    );
}

/// UTF-16 lone low surrogate -> error from the bad unit.
/// OTP: `unicode:characters_to_binary(<<16#DE,16#00,0,72>>, {utf16,big}, utf8)`
///   -> `{error, <<>>, <<222,0,0,72>>}`.
#[test]
fn utf16_lone_low_surrogate_error() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u16_lone_lo",
        "ctb3",
        &[bin(&[0xDE, 0x00, 0, 72]), enc("utf16", "big"), atom("utf8")],
        err(ebin(&[]), ebin(&[222, 0, 0, 72])),
    );
}

/// {utf16,little} odd trailing byte -> incomplete.
/// OTP: `unicode:characters_to_binary(<<72,0,105>>, {utf16,little}, utf8)`
///   -> `{incomplete, <<72>>, <<105>>}`.
#[test]
fn utf16_little_odd_byte_incomplete() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u16le_odd",
        "ctb3",
        &[bin(&[72, 0, 105]), enc("utf16", "little"), atom("utf8")],
        incomplete(ebin(&[72]), ebin(&[105])),
    );
}

// ===========================================================================
// UTF-32
// ===========================================================================

/// utf8 -> {utf32,big}. OTP: `unicode:characters_to_binary("Hi", utf8, {utf32,big})`
///   -> `<<0,0,0,72,0,0,0,105>>`.
#[test]
fn out_utf32_big() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "out_u32be",
        "ctb3",
        &[bin(b"Hi"), atom("utf8"), enc("utf32", "big")],
        ebin(&[0, 0, 0, 72, 0, 0, 0, 105]),
    );
}

/// {utf32,big} -> utf8 (a supplementary codepoint).
/// OTP: `unicode:characters_to_binary(<<0,1,16#F6,0>>, {utf32,big}, utf8)`
///   -> `<<240,159,152,128>>`.
#[test]
fn in_utf32_big_supplementary() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u32be_supp",
        "ctb3",
        &[bin(&[0, 1, 0xF6, 0]), enc("utf32", "big"), atom("utf8")],
        ebin(&[240, 159, 152, 128]),
    );
}

/// UTF-32 codepoint above U+10FFFF -> error.
/// OTP: `unicode:characters_to_binary(<<0,16#11,0,0>>, {utf32,big}, utf8)`
///   -> `{error, <<>>, <<0,17,0,0>>}`.
#[test]
fn utf32_oversize_error() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u32_oversize",
        "ctb3",
        &[bin(&[0, 0x11, 0, 0]), enc("utf32", "big"), atom("utf8")],
        err(ebin(&[]), ebin(&[0, 17, 0, 0])),
    );
}

/// UTF-32 surrogate-range codepoint -> error.
/// OTP: `unicode:characters_to_binary(<<0,0,16#D8,0>>, {utf32,big}, utf8)`
///   -> `{error, <<>>, <<0,0,216,0>>}`.
#[test]
fn utf32_surrogate_error() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u32_surrogate",
        "ctb3",
        &[bin(&[0, 0, 0xD8, 0]), enc("utf32", "big"), atom("utf8")],
        err(ebin(&[]), ebin(&[0, 0, 216, 0])),
    );
}

/// UTF-32 truncated trailing unit (1 valid char + 2 dangling bytes) -> incomplete.
/// OTP: `unicode:characters_to_binary(<<0,0,0,72,0,0>>, {utf32,big}, utf8)`
///   -> `{incomplete, <<72>>, <<0,0>>}`.
#[test]
fn utf32_truncated_tail_incomplete() {
    let vm = build_vm();
    assert_conv(
        &vm,
        "u32_trunc",
        "ctb3",
        &[bin(&[0, 0, 0, 72, 0, 0]), enc("utf32", "big"), atom("utf8")],
        incomplete(ebin(&[72]), ebin(&[0, 0])),
    );
}

// ===========================================================================
// Encoding gate: a bad encoding atom is a badarg (matches the C BIF) and a
// no-op same-encoding conversion stays on the native path.
// ===========================================================================

/// A junk encoding atom raises `badarg` (the native BIF + the C BIF agree).
/// OTP: `unicode:characters_to_binary(<<1>>, utf7, utf8)` -> `error:badarg`.
#[test]
fn bad_encoding_atom_raises_badarg() {
    let vm = build_vm();
    let args = [bin(&[1]), atom("utf7"), atom("utf8")];
    let r = selected_value::run_etf(&vm, "unicode_conv_wrapper", "ctb3", &args);
    assert!(
        r.is_err(),
        "a junk in-encoding must raise badarg, got {r:?}"
    );
}

/// Pinned OTP 29.0.5 raises badarg at the public /2 conversion frame.
/// The C gates in erl_unicode.c defer non-native encodings to unicode.erl.
#[test]
fn bad_encoding_two_argument_calls_keep_public_error_frame() {
    let vm = build_vm();
    let args = [bin(b"a"), atom("bogus")];
    for (wrapper, public) in [
        ("ctb2", "characters_to_binary"),
        ("ctl2", "characters_to_list"),
    ] {
        let failure = selected_value::run_etf(&vm, "unicode_conv_wrapper", wrapper, &args)
            .expect_err("an invalid encoding raises badarg");
        let dreamvm::VmError::CallError(failure) = failure else {
            panic!("{wrapper} returned a non-interpreter error: {failure:?}");
        };
        let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = *failure else {
            panic!("{wrapper} returned a non-exception interpreter failure: {failure:?}");
        };
        let (class, _, reason, stacktrace) = exception.into_parts();
        assert_eq!(class, dreamvm::Class::Error);
        assert_eq!(selected_value::into_etf(reason), atom("badarg"));
        let stacktrace = selected_value::into_etf(stacktrace);
        let EtfTerm::List { elements, .. } = &stacktrace else {
            panic!("{wrapper} must retain its public stack frame: {stacktrace:?}");
        };
        let expected = EtfTerm::Tuple(vec![
            atom("unicode"),
            atom(public),
            EtfTerm::List {
                elements: args.to_vec(),
                tail: Box::new(EtfTerm::Nil),
            },
            EtfTerm::List {
                elements: vec![EtfTerm::Tuple(vec![
                    atom("error_info"),
                    EtfTerm::Map(vec![(atom("module"), atom("erl_stdlib_errors"))]),
                ])],
                tail: Box::new(EtfTerm::Nil),
            },
        ]);
        assert_eq!(
            elements.first(),
            Some(&expected),
            "{wrapper} public error frame differs from OTP"
        );
    }
}

#[test]
fn list_publication_preserves_each_bounded_batch_boundary() {
    let vm = build_vm();
    for len in [0, 1, 63, 64, 65, 129, 8_193] {
        let bytes = vec![b'a'; len];
        assert_conv(
            &vm,
            "bounded_list_publication",
            "ctl2",
            &[bin(&bytes), atom("utf8")],
            elist(vec![E::Int(97); len]),
        );
    }
}

#[test]
fn utf8_window_boundary_keeps_multibyte_and_error_cursors_exact() {
    let vm = build_vm();
    let prefix = vec![b'a'; 4_095];
    for suffix in [&[226, 130, 172, b'z'][..], &[226, 40][..], &[226, 130][..]] {
        let mut bytes = prefix.clone();
        bytes.extend_from_slice(suffix);
        let expected_binary = match suffix {
            [226, 130, 172, b'z'] => ebin(&bytes),
            [226, 40] => err(ebin(&prefix), ebin(suffix)),
            _ => incomplete(ebin(&prefix), ebin(suffix)),
        };
        let converted = elist(vec![E::Int(97); prefix.len()]);
        let expected_list = match suffix {
            [226, 130, 172, b'z'] => {
                let mut values = vec![E::Int(97); prefix.len()];
                values.extend([E::Int(8364), E::Int(122)]);
                elist(values)
            }
            [226, 40] => err(converted, ebin(suffix)),
            _ => incomplete(converted, ebin(suffix)),
        };
        for (fun, expected) in [("ctb2", expected_binary), ("ctl2", expected_list)] {
            assert_conv(
                &vm,
                "window_boundary",
                fun,
                &[bin(&bytes), atom("utf8")],
                expected,
            );
        }
    }
}
