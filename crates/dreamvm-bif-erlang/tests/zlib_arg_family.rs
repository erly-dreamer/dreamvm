//! The `zlib` `arg_*/1` argument family: descriptor-atom errors and MemLevel.
//!
//! Every `zlib` entry point routes its options through a small `arg_X/1` helper
//! in `erts/preloaded/src/zlib.erl` before the NIF sees them, and each of those
//! helpers is TOTAL -- its last clause is a bare
//! `arg_X(_) -> erlang:error(Atom)` naming the offending option. There is no
//! `badarg` anywhere in the family, and a non-atom is not a special case: it
//! falls into the same catch-all clause an unrecognised atom does.
//!
//! ```erlang
//! arg_flush(_)         -> erlang:error(bad_flush_mode).
//! arg_level(_)         -> erlang:error(bad_compression_level).
//! arg_strategy(_)      -> erlang:error(bad_compression_strategy).
//! arg_method(_)        -> erlang:error(bad_compression_method).
//! arg_eos_behavior(_)  -> erlang:error(bad_eos_behavior).
//! arg_bitsz(_)         -> erlang:error(bad_windowbits).
//! arg_mem(_)           -> erlang:error(bad_memlevel).
//! ```
//!
//! Every expected reason below was probed against the pinned OTP 29.0.1, with
//! both an unrecognised atom and a non-atom at each argument position.
//!
//! `MemLevel` gets its own differential. It is not a hint: it selects zlib's
//! internal hash-table size and therefore changes the compressed bytes, so
//! accepting it and substituting the default 8 broke the byte-identity with C
//! BEAM that `zlib_mod` exists to hold. The committed
//! `tests/oracles/zlib_memlevel.txt` carries OTP's output at each of the nine
//! legal levels; regenerate it with
//! `mise exec -- escript crates/dreamvm-bif-erlang/tests/oracles/generate_zlib_stream_oracles.escript`.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

fn ok_term(r: NativeOutcome) -> Term {
    match r {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(e) => panic!(
            "expected Ok but got exception class={} reason={:?}",
            e.class.as_str(),
            e.value
        ),
        other => panic!("expected a plain Term return, got {other:?}"),
    }
}

/// The `error`-class reason atom an outcome raised, or a panic describing what
/// it did instead.
fn error_reason(r: NativeOutcome) -> String {
    match r {
        NativeOutcome::Except(e) => {
            assert_eq!(
                e.class.as_str(),
                "error",
                "zlib arg_* errors are error-class"
            );
            match e.value.view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                other => panic!("expected a bare reason atom, got {other:?}"),
            }
        }
        NativeOutcome::Return(t) => panic!("expected an exception, got Ok({t:?})"),
        other => panic!("expected an exception, got {other:?}"),
    }
}

fn as_binary(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(b) => b.to_vec(),
        ReprView::Nil | ReprView::Cons(_, _) => {
            let mut out = Vec::new();
            collect_iolist(t, &mut out);
            out
        }
        other => panic!("expected a binary or iolist, got {other:?}"),
    }
}

fn collect_iolist(term: &Term, out: &mut Vec<u8>) {
    match term.view() {
        ReprView::Nil => {}
        ReprView::Binary(b) => out.extend_from_slice(b),
        ReprView::Int(n) => out.push(n as u8),
        ReprView::Cons(head, tail) => {
            collect_iolist(head, out);
            collect_iolist(tail, out);
        }
        other => panic!("unexpected iolist element {other:?}"),
    }
}

fn from_hex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "hex must be even length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

// ---------------------------------------------------------------------------
// Descriptor-atom errors
// ---------------------------------------------------------------------------

/// Drive `zlib:deflateInit/6` with one bad argument and return the reason atom.
fn deflate_init_6_reason(bif: &BifTable, args: [Term; 5]) -> String {
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let init_ref = bif
        .lookup("zlib", "deflateInit", 6)
        .expect("zlib:deflateInit/6");
    let z = ok_term(bif.dispatch(open_ref, &[]));
    let [level, method, window_bits, mem_level, strategy] = args;
    error_reason(bif.dispatch(
        init_ref,
        &[z, level, method, window_bits, mem_level, strategy],
    ))
}

#[test]
fn deflate_init_6_names_the_offending_option() {
    let bif = BifTable::new();
    let good = || {
        [
            Term::int(6),
            atom_term("deflated"),
            Term::int(15),
            Term::int(8),
            atom_term("default"),
        ]
    };

    // Level: an unrecognised atom, an out-of-range integer, and a non-atom
    // non-integer all reach `arg_level(_)`.
    for bad_level in [atom_term("badlevel"), Term::int(99), Term::nil()] {
        let mut args = good();
        args[0] = bad_level.clone();
        assert_eq!(
            deflate_init_6_reason(&bif, args),
            "bad_compression_level",
            "level {bad_level:?}"
        );
    }

    // Method: `deflated` is the only one zlib defines. This argument used to be
    // accepted and dropped, so any term "worked".
    for bad_method in [atom_term("badmethod"), Term::int(8)] {
        let mut args = good();
        args[1] = bad_method.clone();
        assert_eq!(
            deflate_init_6_reason(&bif, args),
            "bad_compression_method",
            "method {bad_method:?}"
        );
    }

    // WindowBits: 8..47 or -15..-8.
    for bad_bits in [Term::int(99), Term::int(7), Term::int(-16), atom_term("x")] {
        let mut args = good();
        args[2] = bad_bits.clone();
        assert_eq!(
            deflate_init_6_reason(&bif, args),
            "bad_windowbits",
            "window_bits {bad_bits:?}"
        );
    }

    // MemLevel: 1..9. This argument used to be accepted and dropped too.
    for bad_mem in [Term::int(0), Term::int(10), atom_term("badmem")] {
        let mut args = good();
        args[3] = bad_mem.clone();
        assert_eq!(
            deflate_init_6_reason(&bif, args),
            "bad_memlevel",
            "mem_level {bad_mem:?}"
        );
    }

    // Strategy: an unrecognised atom already raised the right reason; a
    // non-atom used to fall through to badarg.
    for bad_strategy in [atom_term("badstrat"), Term::int(42)] {
        let mut args = good();
        args[4] = bad_strategy.clone();
        assert_eq!(
            deflate_init_6_reason(&bif, args),
            "bad_compression_strategy",
            "strategy {bad_strategy:?}"
        );
    }
}

#[test]
fn deflate_init_2_bad_level_is_bad_compression_level() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let init_ref = bif
        .lookup("zlib", "deflateInit", 2)
        .expect("zlib:deflateInit/2");
    for bad in [
        atom_term("badlevel"),
        Term::int(99),
        Term::tuple(vec![atom_term("tuple"), atom_term("x")]),
    ] {
        let z = ok_term(bif.dispatch(open_ref, &[]));
        assert_eq!(
            error_reason(bif.dispatch(init_ref, &[z, bad.clone()])),
            "bad_compression_level",
            "level {bad:?}"
        );
    }
}

#[test]
fn deflate_bad_flush_is_bad_flush_mode() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let init_ref = bif
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");

    for bad in [atom_term("badflush"), Term::int(42)] {
        let z = ok_term(bif.dispatch(open_ref, &[]));
        ok_term(bif.dispatch(init_ref, std::slice::from_ref(&z)));
        assert_eq!(
            error_reason(bif.dispatch(deflate_ref, &[z, Term::binary(vec![1]), bad.clone()],)),
            "bad_flush_mode",
            "flush {bad:?}"
        );
    }
}

#[test]
fn inflate_init_bad_window_bits_and_eos_behavior() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let init_2_ref = bif
        .lookup("zlib", "inflateInit", 2)
        .expect("zlib:inflateInit/2");
    let init_3_ref = bif
        .lookup("zlib", "inflateInit", 3)
        .expect("zlib:inflateInit/3");

    for bad in [atom_term("badbits"), Term::int(99), Term::int(7)] {
        let z = ok_term(bif.dispatch(open_ref, &[]));
        assert_eq!(
            error_reason(bif.dispatch(init_2_ref, &[z, bad.clone()])),
            "bad_windowbits",
            "window_bits {bad:?}"
        );
    }

    // The EoSBehavior slot is total the same way: a non-atom is
    // `bad_eos_behavior`, not `badarg`.
    for bad in [atom_term("badeos"), Term::int(1)] {
        let z = ok_term(bif.dispatch(open_ref, &[]));
        assert_eq!(
            error_reason(bif.dispatch(init_3_ref, &[z, Term::int(15), bad.clone()])),
            "bad_eos_behavior",
            "eos_behavior {bad:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// MemLevel byte-identity
// ---------------------------------------------------------------------------

/// The Rust twin of the escript's `memlevel_input/0`.
fn memlevel_input() -> Vec<u8> {
    b"the quick brown fox jumps over the lazy dog 0123456789".repeat(760)
}

fn memlevel_oracle() -> Vec<(i64, Vec<u8>)> {
    let text = include_str!("oracles/zlib_memlevel.txt");
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#') && !line.trim().is_empty())
        .map(|line| {
            let (level, hex) = line.split_once(' ').expect("'<mem_level> <hex>' row");
            (level.parse().expect("integer mem level"), from_hex(hex))
        })
        .collect()
}

/// `deflateInit/6` forwards the caller's `MemLevel` to `deflateInit2`, so the
/// compressed bytes match OTP at every one of the nine legal levels.
///
/// The rows are not all equal to one another -- level 1 differs from the rest
/// on this input -- which is what makes the test a proof of forwarding rather
/// than of a shared default.
#[test]
fn deflate_init_6_mem_level_is_byte_identical_to_otp() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let init_ref = bif
        .lookup("zlib", "deflateInit", 6)
        .expect("zlib:deflateInit/6");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let deflate_end_ref = bif
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");

    let input = memlevel_input();
    let rows = memlevel_oracle();
    assert_eq!(rows.len(), 9, "the oracle covers memLevel 1..9");

    let mut seen: Vec<Vec<u8>> = Vec::new();
    for (mem_level, expected) in rows {
        let z = ok_term(bif.dispatch(open_ref, &[]));
        ok_term(bif.dispatch(
            init_ref,
            &[
                z.clone(),
                atom_term("default"),
                atom_term("deflated"),
                Term::int(15),
                Term::int(mem_level),
                atom_term("default"),
            ],
        ));
        let produced = as_binary(&ok_term(bif.dispatch(
            deflate_ref,
            &[z.clone(), Term::binary(input.clone()), atom_term("finish")],
        )));
        ok_term(bif.dispatch(deflate_end_ref, std::slice::from_ref(&z)));
        ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));

        assert_eq!(
            produced, expected,
            "memLevel {mem_level} output must be byte-identical to OTP"
        );
        seen.push(produced);
    }

    assert!(
        seen.windows(2).any(|w| w[0] != w[1]),
        "memLevel must change the output on this input, or the test proves nothing"
    );
}
