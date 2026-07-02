//! Differential fixture for the `<=64`-bit integer-field u64 fast path.
//!
//! `bs_u64_fastpath.beam` (compiled from
//! `crates/dreamvm-test-fixtures/sources/bs_u64_fastpath.erl` against the OTP
//! 29.0.1 toolchain pinned in `mise.toml`, per ADR 0008) sweeps
//! `bs_get_integer2` / `bs_put_integer` across every field width from 1 to 64
//! bits -- sub-byte, byte multiples, the odd non-byte widths that straddle
//! byte boundaries, and the 63/64-bit fixnum-vs-bignum edge -- signed and
//! unsigned, big- and little-endian, aligned and (via a 3-bit leading field)
//! byte-straddling.
//!
//! DREAM routes those `<=64`-bit fields through the u64-register fast path
//! (`dreamvm-term` `match_context::get_integer_u64` /
//! `binary_builder::push_u64_*`) instead of the arbitrary-precision BigInt
//! accumulator. This test drives that path through the interpreter and pins
//! the result against the deep list live OTP 29.0.1 returns for the same
//! fixture. The existing `bin_match` / `bin_construct` oracle fixtures only
//! reach 16-bit widths; this covers the wider fields (24/32/48/56/63/64) and
//! the unsigned-64 boundary where the field value exceeds `i64` and must box
//! as a bignum (`17356517385562371090` below).
//!
//! The expected strings are the verbatim `~w` output of `erl` running the
//! committed `.beam`:
//!   `bs_u64_fastpath:extract()` and `bs_u64_fastpath:construct()`.

use dreamvm_test_harness::Harness;

fn harness() -> Harness {
    let mut h = Harness::new();
    h.load_fixture("bs_u64_fastpath")
        .expect("bs_u64_fastpath.beam must load");
    h
}

/// Call a 0-arity fixture function and assert its returned term equals the
/// OTP-verified expected term parsed from `expected`.
fn assert_returns(h: &Harness, func: &str, expected: &str) {
    let got = match h.call("bs_u64_fastpath", func, &[]).result {
        Ok(t) => t,
        Err(e) => panic!("{func} raised, expected a value: {e}"),
    };
    let want = dreamvm_test_harness::parse_term_notation(expected)
        .unwrap_or_else(|e| panic!("expected term for {func} failed to parse: {e}"));
    assert_eq!(
        got, want,
        "{func}: DREAM diverged from OTP 29.0.1 on the u64 bit-field sweep"
    );
}

/// Extraction across the full 1..64-bit width sweep, unsigned/signed,
/// big/little, aligned and byte-straddling. Each tuple is
/// `{Width, UBig, SBig, ULittle, SLittle, UBigAt3, SBigAt3, ULittleAt3}`.
#[test]
fn extract_u64_bitfield_sweep_matches_otp() {
    let h = harness();
    assert_returns(
        &h,
        "extract",
        "[{1,0,0,0,0,1,-1,1},{2,0,0,0,0,2,-2,2},{3,0,0,0,0,4,-4,4},{4,1,1,1,1,9,-7,9},{5,2,2,2,2,18,-14,18},{6,4,4,4,4,36,-28,36},{7,9,9,9,9,72,-56,72},{8,18,18,18,18,145,-111,145},{9,36,36,18,18,291,-221,401},{12,291,291,786,786,2330,-1766,2705},{15,2330,2330,6674,6674,18641,-14127,20881},{16,4660,4660,13330,13330,37282,-28254,41617},{17,9320,9320,13330,13330,74565,-56507,107153},{23,596523,596523,2831378,2831378,4772185,-3616423,5874321},{24,1193046,1193046,5649426,5649426,9544371,-7232845,11772561},{25,2386092,2386092,5649426,5649426,19088743,-14465689,28549777},{31,152709948,152709948,1012282386,1012282386,1221679586,-925804062,1655939729},{32,305419896,305419896,2018915346,2018915346,2443359172,-1851608124,3300106897},{33,610839793,610839793,6313882642,-2276051950,4886718345,-3703216247,7595074193},{40,78187493530,78187493530,663443878930,-436067748846,625499948245,-474011679531,918128140945},{48,20015998343868,20015998343868,207371629900818,-74103346809838,160127986750950,-121346989959706,253805802529425},{56,5124095576030430,5124095576030430,62694816459666450,-9362777578261486,40992764608243447,-31064829429684489,69778125050061457},{63,655884233731895160,655884233731895160,8709606101011018770,-513765935843757038,5247073869855161280,-3976298166999614528,4681464143477449361},{64,1311768467463790320,1311768467463790320,17356517385562371090,-1090226688147180526,10494147739710322560,-7952596333999229056,9293150161904837265}]",
    );
}

/// Construction across the same width sweep, proven by re-extraction. Each
/// tuple is `{Width, ReadUnsignedBig, ReadLittleAsBig, ReadSignedBig,
/// BitSize, ReadUnaligned}`; `ReadLittleAsBig` (a big-endian read of the
/// little-endian-constructed bytes) pins the construction byte order, and the
/// unaligned column pins construction off a byte boundary.
#[test]
fn construct_u64_bitfield_sweep_matches_otp() {
    let h = harness();
    assert_returns(
        &h,
        "construct",
        "[{1,0,0,0,1,0},{2,0,0,0,2,0},{3,0,0,0,3,0},{4,0,0,0,4,0},{5,16,16,-16,5,16},{6,48,48,-16,6,48},{7,112,112,-16,7,112},{8,240,240,-16,8,240},{9,240,480,240,9,240},{12,3824,3854,-272,12,3824},{15,24304,30814,-8464,15,24304},{16,57072,61662,-8464,16,57072},{17,57072,123324,57072,17,57072},{23,3989232,7892796,3989232,23,3989232},{24,12377840,15785660,-4399376,24,12377840},{25,12377840,31571320,12377840,25,12377840},{31,448585456,2020564506,448585456,31,448585456},{32,2596069104,4041129114,-1698898192,32,2596069104},{33,2596069104,8082258228,2596069104,33,2596069104},{40,517992144624,1034529053304,517992144624,40,517992144624},{48,95075992133360,264839437645910,95075992133360,48,95075992133360},{56,14731774781087472,67798896037353012,14731774781087472,56,14731774781087472},{63,1311768467463790320,8678258692781185554,1311768467463790320,63,1311768467463790320},{64,1311768467463790320,17356517385562371090,1311768467463790320,64,1311768467463790320}]",
    );
}
