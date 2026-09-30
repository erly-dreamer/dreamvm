//! P0 HTTP/2 regression: a FAILED sub-byte `bs_match` must leave the source
//! binary intact for the next function clause.
//!
//! A failable sub-byte binary pattern (`f(<<2#001:3, _/bitstring>>) -> ...;
//! f(B) -> ...`) compiles to `bs_start_match3` -> `bs_get_position` (save the
//! start position) -> `bs_match`, with a `bs_set_position` (restore) +
//! `bs_get_tail` on the fail label. When the leading literal mismatches, OTP
//! restores the saved position so the fall-through clause re-binds the ORIGINAL
//! binary. DREAM previously leaked the advanced offset into the next clause
//! (`{fallthrough,0}` instead of OTP's `{fallthrough,1}`), which broke every
//! failable sub-byte clause -- notably hpax/HPACK HTTP/2 header decoding.
//!
//! This is the failing-first proof for that fix. The fixture
//! (`bs_match_fail_restore.beam`, compiled from `sources/bs_match_fail_restore.erl`
//! against the OTP 29.0.5 toolchain pinned in `mise.toml`) is a real `.beam`
//! per ADR 0008; the expected values below are byte-for-byte what OTP 29.0.5
//! returns (captured from `erl` directly).
//!
//! OTP source for the save/restore semantics:
//! `erts/emulator/beam/erl_bits.c` (`erts_bs_get_position` /
//! `erts_bs_set_position`) and `erts/emulator/beam/emu/ops.tab` (the
//! `bs_get_position` / `bs_set_position` / `bs_match` rewrites). The
//! function-clause binary pattern is lowered with a per-attempt
//! save-on-entry / restore-on-fail of the match-context position.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

/// Build a byte-aligned binary `Term` from a single byte.
fn byte(b: u8) -> Term {
    Term::Binary(vec![b])
}

/// Build a byte-aligned binary `Term` from a slice of bytes.
fn bytes(bs: &[u8]) -> Term {
    Term::Binary(bs.to_vec())
}

/// Parse the expected OTP value via the shared term-notation parser and assert
/// the call returns it exactly.
fn assert_returns(harness: &Harness, func: &str, arg: Term, expected: &str) {
    let result = harness.call("bs_match_fail_restore", func, &[arg]);
    let got = match result.result.map(portable) {
        Ok(t) => t,
        Err(e) => panic!("{func} returned an error, expected {expected:?}: {e}"),
    };
    let want = dreamvm_test_harness::parse_term_notation(expected)
        .unwrap_or_else(|e| panic!("expected term {expected:?} failed to parse: {e}"));
    assert_eq!(
        got, want,
        "{func}: DREAM returned {got:?}, OTP 29.0.5 returns {want:?}"
    );
}

fn harness() -> Harness {
    let mut h = Harness::new();
    h.load_fixture("bs_match_fail_restore")
        .expect("bs_match_fail_restore.beam must load");
    h
}

/// The minimal differential repro: the first clause's 3-bit literal fails to
/// match <<130>>; the fall-through clause must see the original (1-byte) binary.
#[test]
fn failed_subbyte_match_restores_source_for_next_clause() {
    let h = harness();
    // 130 = 2#10000010; top 3 bits = 2#100 != 2#001 -> first clause fails.
    assert_returns(&h, "f", byte(130), "{fallthrough, 1}");
    // 2#001:3 followed by 5 zero bits == one byte 0b00100000 = 32 -> matches.
    assert_returns(&h, "f", byte(0b0010_0000), "matched");
}

/// An HPACK-shaped leading-bit dispatch: each earlier clause that fails must
/// restore the offset so the next clause re-matches from bit 0. Models the
/// hpax/HTTP-2 HPACK header-field dispatch (indexed / literal / table-size).
#[test]
fn hpack_shaped_leading_bit_dispatch() {
    let h = harness();
    // 130 = 2#10000010: leading 1 -> indexed, Index = 2#0000010 = 2.
    assert_returns(&h, "hpack_shape", byte(130), "{indexed, 2}");
    // 2#01000001: leading 01 -> literal_inc, Index = 2#000001 = 1.
    assert_returns(&h, "hpack_shape", byte(0b0100_0001), "{literal_inc, 1}");
    // 2#00100010: leading 001 -> table_size, MaxSize = 2#00010 = 2.
    assert_returns(&h, "hpack_shape", byte(0b0010_0010), "{table_size, 2}");
    // 2#00010011: leading 0001 -> literal_never, Index = 2#0011 = 3.
    assert_returns(&h, "hpack_shape", byte(0b0001_0011), "{literal_never, 3}");
    // 2#00001111: none of the prefixes match -> fall through, byte_size 1.
    assert_returns(&h, "hpack_shape", byte(0b0000_1111), "{fallthrough, 1}");
}

/// Nested match: the outer clause binds a sub-byte tail, the body re-matches
/// it; the first inner clause fails and the second must see the intact tail.
#[test]
fn nested_subbyte_match_restores_inner_tail() {
    let h = harness();
    // 0b00111111: Tag:3 = 1, Rest = 0b11111 (5 bits). Inner first clause needs
    // 8 bits -> fails; second clause -> {tag,1,rest,5}.
    assert_returns(&h, "nested", byte(0b0011_1111), "{tag, 1, rest, 5}");
    // 0b10100000: Tag:3 = 5, Rest = 0b00000 (5 bits) -> {tag,5,rest,5}.
    assert_returns(&h, "nested", byte(0b1010_0000), "{tag, 5, rest, 5}");
}

/// A match that PARTIALLY succeeds (consumes the first 8-bit field) then fails
/// on a later field. The offset advanced mid-pattern; on failure it must STILL
/// restore to the clause start so the next clause sees the whole binary.
#[test]
fn partial_match_then_fail_still_restores() {
    let h = harness();
    // <<1, 2>>: first clause reads A=1, then needs next 3 bits == 2#111; byte 2
    // = 2#00000010, top 3 bits = 2#000 -> fails AFTER advancing 8 bits.
    assert_returns(&h, "partial_then_fail", bytes(&[1, 2]), "{fallthrough, 2}");
    // <<1, 2#11100000>>: A=1, next 3 bits = 2#111 -> first clause matches.
    assert_returns(&h, "partial_then_fail", bytes(&[1, 0b1110_0000]), "first");
}

/// Successful sub-byte matches must stay correct (no over-restore regression).
#[test]
fn successful_subbyte_match_unaffected() {
    let h = harness();
    // 0b00100000: 2#001:3 then Rest = 5 bits -> {ok, 5}.
    assert_returns(&h, "success", byte(0b0010_0000), "{ok, 5}");
    // 255 = 2#11111111: first clause fails -> {other, 1}.
    assert_returns(&h, "success", byte(255), "{other, 1}");
}

/// Two-clause dispatch where the failing clause has a fixed-size body that
/// leaves the offset partway; the surviving clause inspects byte_size.
#[test]
fn fixed_size_failing_clause_restores() {
    let h = harness();
    // 0b00100000 followed by a zero byte: 2#001:3 + 13 bits == exactly 16 bits.
    assert_returns(&h, "two_clause_size", bytes(&[0b0010_0000, 0]), "exact16");
    // <<255,255,255>>: first clause needs exactly 16 bits -> fails; {rest, 3}.
    assert_returns(&h, "two_clause_size", bytes(&[255, 255, 255]), "{rest, 3}");
}
