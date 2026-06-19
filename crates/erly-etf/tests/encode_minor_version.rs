//! Differential tests for `term_to_binary/2`'s `{minor_version, V}`.
//!
//! The golden bytes are captured from OTP 29.0.1 (the `mise.toml`-
//! pinned reference) via, e.g.:
//!
//! ```text
//! erl -noshell -eval \
//!   'io:format("~w~n",[term_to_binary(my_atom,[{minor_version,0}])]), halt().'
//! ```
//!
//! The matrix under test (see the encoder's module docs):
//!
//! | minor | latin-1 atom  | >U+00FF atom | float           |
//! |-------|---------------|--------------|-----------------|
//! | 0     | `ATOM_EXT`100 | UTF-8 119    | `FLOAT_EXT` 99  |
//! | 1     | `ATOM_EXT`100 | UTF-8 119    | `NEW_FLOAT_EXT` |
//! | 2     | UTF-8 119     | UTF-8 119    | `NEW_FLOAT_EXT` |

use erly_etf::{
    EncodeOpts, EtfFloat, MinorVersion, Term, decode_with_prefix, encode_with_prefix_opts,
};
use erly_symbols::Atom;

fn enc(term: &Term, mv: MinorVersion) -> Vec<u8> {
    encode_with_prefix_opts(term, EncodeOpts { minor_version: mv })
}

fn float_term(f: f64) -> Term {
    Term::Float(EtfFloat::try_from(f).expect("finite float"))
}

// --- Atoms -----------------------------------------------------------------

#[test]
fn ascii_atom_mv0_is_latin1_atom_ext() {
    // OTP: term_to_binary(my_atom, [{minor_version,0}])
    let golden = [
        131, 100, 0, 7, 109, 121, 95, 97, 116, 111, 109, // d \0 \7 "my_atom"
    ];
    let term = Term::Atom(Atom::known("my_atom"));
    assert_eq!(enc(&term, MinorVersion::V0), golden);
}

#[test]
fn ascii_atom_mv1_is_latin1_atom_ext() {
    // mv1 still clears DFLAG_UTF8_ATOMS, so atoms stay latin-1.
    let golden = [131, 100, 0, 7, 109, 121, 95, 97, 116, 111, 109];
    let term = Term::Atom(Atom::known("my_atom"));
    assert_eq!(enc(&term, MinorVersion::V1), golden);
}

#[test]
fn ascii_atom_mv2_is_utf8_small_atom() {
    // OTP: term_to_binary(my_atom, [{minor_version,2}])
    let golden = [131, 119, 7, 109, 121, 95, 97, 116, 111, 109]; // w \7 "my_atom"
    let term = Term::Atom(Atom::known("my_atom"));
    assert_eq!(enc(&term, MinorVersion::V2), golden);
}

#[test]
fn latin1_supplement_atom_mv0_transcodes_to_single_byte() {
    // 'é' is U+00E9 (codepoint 233), latin-1-representable -> 1 byte.
    // OTP: term_to_binary(list_to_atom([233]), [{minor_version,0}])
    let golden = [131, 100, 0, 1, 233];
    let term = Term::Atom(Atom::from_utf8("é".as_bytes()).unwrap());
    assert_eq!(enc(&term, MinorVersion::V0), golden);
    assert_eq!(enc(&term, MinorVersion::V1), golden);
    // mv2: 2-byte UTF-8 small atom.
    let golden_v2 = [131, 119, 2, 195, 169];
    assert_eq!(enc(&term, MinorVersion::V2), golden_v2);
}

#[test]
fn above_latin1_atom_falls_back_to_utf8_even_under_mv0() {
    // U+2603 (snowman, codepoint 9731) has no latin-1 form. OTP's
    // enc_atom hits the `a->latin1_chars < 0` branch and emits the
    // UTF-8 tag regardless of minor_version.
    // OTP: term_to_binary(list_to_atom([16#2603]), [{minor_version,0}])
    let golden = [131, 119, 3, 226, 152, 131]; // w \3 utf8("☃")
    let term = Term::Atom(Atom::from_utf8("\u{2603}".as_bytes()).unwrap());
    assert_eq!(enc(&term, MinorVersion::V0), golden);
    assert_eq!(enc(&term, MinorVersion::V1), golden);
    assert_eq!(enc(&term, MinorVersion::V2), golden);
}

// --- Floats ----------------------------------------------------------------

#[test]
fn float_mv0_is_ascii_float_ext() {
    // OTP: term_to_binary(3.25, [{minor_version,0}]) ->
    //   <<131,99,"3.25000000000000000000e+00",0,0,0,0,0>>
    let golden = [
        131, 99, 51, 46, 50, 53, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48,
        48, 48, 101, 43, 48, 48, 0, 0, 0, 0, 0,
    ];
    assert_eq!(enc(&float_term(3.25), MinorVersion::V0), golden);
}

#[test]
fn float_mv0_negative_and_exponent_forms() {
    // -2.5
    let golden_neg = [
        131, 99, 45, 50, 46, 53, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48,
        48, 48, 48, 101, 43, 48, 48, 0, 0, 0, 0,
    ];
    assert_eq!(enc(&float_term(-2.5), MinorVersion::V0), golden_neg);

    // 1.0e300 -- large positive exponent (3 exponent digits).
    let golden_big = [
        131, 99, 49, 46, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 53, 50,
        53, 48, 101, 43, 51, 48, 48, 0, 0, 0, 0,
    ];
    assert_eq!(enc(&float_term(1.0e300), MinorVersion::V0), golden_big);

    // 0.1 -- negative exponent.
    let golden_tenth = [
        131, 99, 49, 46, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 53, 53,
        53, 49, 101, 45, 48, 49, 0, 0, 0, 0, 0,
    ];
    assert_eq!(enc(&float_term(0.1), MinorVersion::V0), golden_tenth);

    // 0.0
    let golden_zero = [
        131, 99, 48, 46, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48,
        48, 48, 101, 43, 48, 48, 0, 0, 0, 0, 0,
    ];
    assert_eq!(enc(&float_term(0.0), MinorVersion::V0), golden_zero);
}

#[test]
fn float_mv1_is_new_float_ext() {
    // mv1 keeps DFLAG_NEW_FLOATS -- floats are the modern 8-byte form.
    // OTP: term_to_binary(3.25, [{minor_version,1}])
    let golden = [131, 70, 64, 10, 0, 0, 0, 0, 0, 0];
    assert_eq!(enc(&float_term(3.25), MinorVersion::V1), golden);
}

#[test]
fn float_mv2_is_new_float_ext() {
    let golden = [131, 70, 64, 10, 0, 0, 0, 0, 0, 0];
    assert_eq!(enc(&float_term(3.25), MinorVersion::V2), golden);
}

// --- Compound + round-trip -------------------------------------------------

#[test]
fn compound_term_mv0() {
    // OTP: term_to_binary({ok, 3.25, my_atom}, [{minor_version,0}])
    // Verbatim binary_to_list(...) from OTP; see header for the call.
    // small tuple arity 3 | ATOM_EXT "ok" | FLOAT_EXT "3.25..." | ATOM_EXT "my_atom".
    let golden = [
        131, 104, 3, 100, 0, 2, 111, 107, 99, 51, 46, 50, 53, 48, 48, 48, 48, 48, 48, 48, 48, 48,
        48, 48, 48, 48, 48, 48, 48, 48, 48, 101, 43, 48, 48, 0, 0, 0, 0, 0, 100, 0, 7, 109, 121,
        95, 97, 116, 111, 109,
    ];
    let term = Term::Tuple(vec![
        Term::Atom(Atom::known("ok")),
        float_term(3.25),
        Term::Atom(Atom::known("my_atom")),
    ]);
    assert_eq!(enc(&term, MinorVersion::V0), golden);
}

/// Decode must read back exactly what each minor version wrote. The
/// decoder already accepts the legacy `ATOM_EXT` / `FLOAT_EXT` tags
/// and widens them, so a legacy-encoded term round-trips to the same
/// `Term`.
#[test]
fn round_trip_all_minor_versions() {
    let terms = vec![
        Term::Atom(Atom::known("my_atom")),
        Term::Atom(Atom::from_utf8("é".as_bytes()).unwrap()),
        Term::Atom(Atom::from_utf8("\u{2603}".as_bytes()).unwrap()),
        float_term(3.25),
        float_term(-2.5),
        float_term(0.0),
        float_term(1.0e300),
        Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            float_term(0.1),
            Term::Atom(Atom::known("my_atom")),
        ]),
    ];
    for mv in [MinorVersion::V0, MinorVersion::V1, MinorVersion::V2] {
        for term in &terms {
            let bytes = enc(term, mv);
            let decoded = decode_with_prefix(&bytes)
                .unwrap_or_else(|e| panic!("decode {term:?} at {mv:?}: {e:?}"));
            assert_eq!(
                &decoded, term,
                "round-trip mismatch for {term:?} at minor_version {mv:?}",
            );
        }
    }
}
