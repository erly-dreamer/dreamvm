//! Direct inverse streaming smoke tests for zlib resource operations.
//!
//! Public one-shot behavior runs through the real preloaded zlib.beam wrappers
//! in the CLI differential. These tests
//! retain only direct streaming BIF behavior until that raw authority retires.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};

fn binary_term(bytes: Vec<u8>) -> Term {
    Term::binary(bytes)
}

/// Flatten a streaming `zlib` result. `zlib:deflate/2,3` and `inflate/2,3`
/// answer an `iolist()`, which every OTP example passes through
/// `iolist_to_binary/1`; the assertions here compare the bytes for the same
/// reason.
fn iolist_bytes(t: &Term) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Binary(b) => {
                out.extend_from_slice(b);
                return out;
            }
            ReprView::Nil => return out,
            ReprView::Cons(head, tail) => {
                out.extend_from_slice(&iolist_bytes(head));
                cur = tail.clone();
            }
            other => panic!("expected binary or iolist, got {other:?}"),
        }
    }
}

fn unwrap_bif_return(r: NativeOutcome) -> Term {
    match r {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(_) => {
            unreachable!("Except is surfaced via the outer Err, not this arm")
        }
        NativeOutcome::Trap(_) => {
            unreachable!("zlib BIFs are synchronous; Trap is impossible here")
        }
        NativeOutcome::Yielding(_) => {
            unreachable!("zlib BIFs do not yield CPU continuations")
        }
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    }
}

// ---------------------------------------------------------------------------
// Streaming round-trip tests (constructed-input; not OTP-committed bytes)
// ---------------------------------------------------------------------------

/// Streaming deflate/inflate round-trip for the default zlib format.
///
/// This exercises the streaming BIFs (`open`, `deflateInit`, `deflate` with
/// `finish`, `deflateEnd`, `inflateInit`, `inflate`, `inflateEnd`, `close`)
/// on the same data path as a round-trip. Not OTP-byte-committed because the
/// streaming output is compressed data; the property under test is correctness,
/// not exact byte identity.
#[test]
fn zlib_streaming_deflate_inflate_roundtrip() {
    let bif_table = BifTable::new();

    let open_ref = bif_table.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif_table.lookup("zlib", "close", 1).expect("zlib:close/1");
    let deflate_init_ref = bif_table
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let deflate_ref = bif_table
        .lookup("zlib", "deflate", 3)
        .expect("zlib:deflate/3");
    let deflate_end_ref = bif_table
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let inflate_init_ref = bif_table
        .lookup("zlib", "inflateInit", 1)
        .expect("zlib:inflateInit/1");
    let inflate_ref = bif_table
        .lookup("zlib", "inflate", 2)
        .expect("zlib:inflate/2");
    let inflate_end_ref = bif_table
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");

    let input_data = b"streaming deflate/inflate round-trip test data";
    let finish_atom = atom_term("finish");

    let z = unwrap_bif_return(bif_table.dispatch(open_ref, &[]));

    unwrap_bif_return(bif_table.dispatch(deflate_init_ref, std::slice::from_ref(&z)));

    let compressed = unwrap_bif_return(bif_table.dispatch(
        deflate_ref,
        &[
            z.clone(),
            binary_term(input_data.to_vec()),
            finish_atom.clone(),
        ],
    ));

    unwrap_bif_return(bif_table.dispatch(deflate_end_ref, std::slice::from_ref(&z)));

    unwrap_bif_return(bif_table.dispatch(inflate_init_ref, std::slice::from_ref(&z)));

    let decompressed = unwrap_bif_return(bif_table.dispatch(inflate_ref, &[z.clone(), compressed]));

    assert_eq!(
        iolist_bytes(&decompressed),
        input_data,
        "streaming round-trip must recover original bytes"
    );

    unwrap_bif_return(bif_table.dispatch(inflate_end_ref, std::slice::from_ref(&z)));
    unwrap_bif_return(bif_table.dispatch(close_ref, &[z]));

    eprintln!("zlib_streaming_deflate_inflate_roundtrip: passed");
}

/// Streaming gzip round-trip using `deflateInit/6` with `WindowBits = 31`
/// (the gzip window flag: 16 + 15).
#[test]
fn zlib_streaming_gzip_roundtrip() {
    let bif_table = BifTable::new();

    let open_ref = bif_table.lookup("zlib", "open", 0).expect("zlib:open/0");
    let deflate_init_6_ref = bif_table
        .lookup("zlib", "deflateInit", 6)
        .expect("zlib:deflateInit/6");
    let deflate_ref = bif_table
        .lookup("zlib", "deflate", 3)
        .expect("zlib:deflate/3");
    let deflate_end_ref = bif_table
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let inflate_init_2_ref = bif_table
        .lookup("zlib", "inflateInit", 2)
        .expect("zlib:inflateInit/2");
    let inflate_ref = bif_table
        .lookup("zlib", "inflate", 2)
        .expect("zlib:inflate/2");
    let inflate_end_ref = bif_table
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");
    let close_ref = bif_table.lookup("zlib", "close", 1).expect("zlib:close/1");

    let input_data = b"gzip streaming round-trip";

    let z = unwrap_bif_return(bif_table.dispatch(open_ref, &[]));

    // deflateInit(Z, default, deflated, 31, 8, default)
    // WindowBits = 31 = 16 + 15 -> gzip format.
    unwrap_bif_return(bif_table.dispatch(
        deflate_init_6_ref,
        &[
            z.clone(),
            atom_term("default"),  // level
            atom_term("deflated"), // method
            Term::int(31),         // window_bits: gzip
            Term::int(8),          // mem_level (ignored by flate2)
            atom_term("default"),  // strategy (ignored by flate2)
        ],
    ));

    let compressed = unwrap_bif_return(bif_table.dispatch(
        deflate_ref,
        &[
            z.clone(),
            binary_term(input_data.to_vec()),
            atom_term("finish"),
        ],
    ));

    unwrap_bif_return(bif_table.dispatch(deflate_end_ref, std::slice::from_ref(&z)));

    // inflateInit(Z, 31) -- auto-detect gzip.
    unwrap_bif_return(bif_table.dispatch(inflate_init_2_ref, &[z.clone(), Term::int(31)]));

    let decompressed = unwrap_bif_return(bif_table.dispatch(inflate_ref, &[z.clone(), compressed]));

    assert_eq!(
        iolist_bytes(&decompressed),
        input_data,
        "gzip streaming round-trip must recover original bytes"
    );

    unwrap_bif_return(bif_table.dispatch(inflate_end_ref, std::slice::from_ref(&z)));
    unwrap_bif_return(bif_table.dispatch(close_ref, &[z]));

    eprintln!("zlib_streaming_gzip_roundtrip: passed");
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    let a = erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom");
    Term::atom(a)
}
