#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
use core::cmp::Ordering;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_core_heap::bigint::{
    bigint_abs, bigint_add, bigint_add_probe, bigint_band, bigint_bnot, bigint_bor, bigint_bsl,
    bigint_bsl_i64, bigint_bsr, bigint_bsr_i64, bigint_bxor, bigint_div, bigint_div_rem,
    bigint_mul, bigint_neg, bigint_rem, bigint_sub, bigint_to_f64, bigint_to_f64_in_heap, from_i64,
    from_i128, from_sign_and_limbs, from_u64, from_u128, read_bigint_limbs, read_bigint_view,
    to_i64_in_heap, to_i128_in_heap,
};
use dreamvm_core_heap::binary::{
    alloc_binary_raw, alloc_sub_bin_raw, sub_binary_slice_raw, sub_bitstring_slice_raw,
};
use dreamvm_core_heap::compare::beam_eq_exact_in_source;
use dreamvm_core_heap::compare::{
    beam_cmp, beam_cmp_in_heap, beam_cmp_probe, beam_eq_arith, beam_eq_arith_in_heap,
    beam_eq_exact, beam_eq_exact_in_heap, beam_eq_exact_probe,
};
use dreamvm_core_heap::ets_full::{
    DetachedRow, EtsTable, EtsTableType, hash_term_exact, term_eq_exact_cross,
};
use dreamvm_core_heap::flatmap::{alloc_flatmap_pairs_raw, alloc_flatmap_pairs_with_atoms_raw};
use dreamvm_core_heap::hamt::{
    alloc_empty_hamt_raw, dream_map_hash64, hamt_get_in_heap, hamt_insert_raw, hamt_remove_raw,
    map_put_raw,
};
use dreamvm_core_heap::portable_hash::phash2_turn_read;
use dreamvm_core_heap::term_cmp::map_get_general;
use dreamvm_core_heap::{HeapErr, HeapMut, RegionOwner};
use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_HAS_MOD_ID, CLOSURE_FLAG_WIRE_FUN,
    ERR_SENTINEL_TAG, FunIdentity, FunIdentityTable, FunLambda, HDR_BIG_INT, HDR_SUBTAG_MASK,
    HeaderSubtag, HeaderWord, RawWord, SMALL_MAX, SMALL_MIN, SPACE_OLD, SPACE_YOUNG, TAG_BOXED,
    TAG_CONS, TAG_FORWARD, TAG_OVERFLOW, TAG_SMALL,
};

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_i128(&mut self) -> i128 {
        let lo = self.next() as u128;
        let hi = self.next() as u128;
        ((hi << 64) | lo) as i128
    }
}

fn assert_canonical_int(owner: &mut RegionOwner, w: RawWord, expected_i128: Option<i128>) {
    if let Some(v) = expected_i128
        && v >= SMALL_MIN as i128
        && v <= SMALL_MAX as i128
    {
        assert_eq!(w.tag(), TAG_SMALL, "expected Small for {v}, got {w:?}");
        assert_eq!(w.as_small(), Some(v as i64));
        return;
    }
    if let Some(s) = w.as_small() {
        assert!(
            expected_i128.is_none(),
            "Small {s} where boxed {expected_i128:?} was expected"
        );
        assert!((SMALL_MIN..=SMALL_MAX).contains(&s));
        return;
    }
    assert_eq!(w.tag(), TAG_BOXED, "expected boxed BigInt, got {w:?}");
    owner
        .with_turn_read(w, |read, bw| {
            let view = read_bigint_view(read, bw).expect("valid BigInt header");
            assert!(view.limb_count() >= 1);
            assert_ne!(view.limb(view.limb_count() - 1), 0);
            if view.limb_count() == 1 {
                let mag = view.limb(0);
                if view.is_negative {
                    assert!(
                        mag > SMALL_MIN.unsigned_abs(),
                        "non-canonical neg BigInt {mag}"
                    );
                } else {
                    assert!(mag > SMALL_MAX as u64, "non-canonical pos BigInt {mag}");
                }
            }
        })
        .unwrap();
    // A supplied boxed expectation must decode to exactly that value, not merely to any
    // canonically shaped bigint.
    if let Some(v) = expected_i128 {
        owner
            .with_heap_mut(|heap| {
                assert_eq!(
                    to_i128_in_heap(heap, w),
                    Some(v),
                    "boxed word must decode to {v}"
                );
            })
            .unwrap();
    }
}

fn run_erl(eval: &str) -> String {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let mut cmd = Command::new(erl);
    cmd.current_dir(repo_root)
        .args([
            "-noshell",
            "-eval",
            eval,
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
        ])
        .stdin(std::process::Stdio::null());
    let out = dreamvm_test_toolchain::output_bounded(&mut cmd, Duration::from_secs(10));
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn mixed_flatmap_exact_equality_matches_composite_keys_in_either_order() {
    let atoms = AtomTable::new();
    let z = RawWord::atom(atoms.intern("z"));
    let a = RawWord::atom(atoms.intern("a"));
    let mut owner = RegionOwner::with_capacity(128, 0);
    owner
        .with_heap_mut(|heap| {
            let z_key = heap.alloc_tuple(&[z]);
            let a_key = heap.alloc_tuple(&[a]);
            let pairs = [(z_key, RawWord::small(1)), (a_key, RawWord::small(2))];
            let by_index = alloc_flatmap_pairs_raw(heap, &pairs).unwrap();
            let by_name = alloc_flatmap_pairs_with_atoms_raw(heap, Some(&atoms), &pairs).unwrap();
            let wrong = alloc_flatmap_pairs_with_atoms_raw(
                heap,
                Some(&atoms),
                &[(z_key, RawWord::small(2)), (a_key, RawWord::small(1))],
            )
            .unwrap();
            assert!(beam_eq_exact_in_heap(heap, Some(&atoms), by_index, by_name));
            assert!(beam_eq_exact_in_heap(heap, None, by_name, by_index));
            assert!(!beam_eq_exact_in_heap(heap, None, by_index, wrong));
            assert_eq!(
                beam_cmp_in_heap(heap, Some(&atoms), by_name, by_index, true),
                Ordering::Equal
            );

            let row = DetachedRow::from_heap_mut(heap, by_name).unwrap();
            let other = DetachedRow::from_heap_mut(heap, wrong).unwrap();
            assert!(term_eq_exact_cross(
                &*heap,
                by_index,
                &row,
                row.root,
                Some(&atoms)
            ));
            assert!(!term_eq_exact_cross(
                &row,
                row.root,
                &other,
                other.root,
                Some(&atoms)
            ));
            let nested_a = alloc_flatmap_pairs_raw(heap, &[(by_index, a), (wrong, z)]).unwrap();
            let nested_b = alloc_flatmap_pairs_raw(heap, &[(wrong, z), (by_name, a)]).unwrap();
            assert!(beam_eq_exact_in_heap(heap, None, nested_a, nested_b));
        })
        .unwrap();
}

#[test]
fn bigint_canonical_small_boundaries_and_demotion() {
    let mut owner = RegionOwner::with_capacity(256, 256);

    let ((cases, demoted_zero), ov) = owner
        .with_heap_mut(|heap| {
            let s_max = RawWord::small(SMALL_MAX);
            let s_min = RawWord::small(SMALL_MIN);

            let max_plus_1 = bigint_add(heap, s_max, RawWord::small(1)).unwrap();
            let min_minus_1 = bigint_sub(heap, s_min, RawWord::small(1)).unwrap();
            let neg_min = bigint_neg(heap, s_min).unwrap();
            let abs_min = bigint_abs(heap, s_min).unwrap();
            let back_to_max = bigint_sub(heap, max_plus_1, RawWord::small(1)).unwrap();
            let back_to_min = bigint_add(heap, min_minus_1, RawWord::small(1)).unwrap();
            let neg_max_plus_1 = bigint_neg(heap, max_plus_1).unwrap();
            let neg_zero = from_sign_and_limbs(heap, true, &[0, 0, 0]);
            let trailing_zeros = from_sign_and_limbs(heap, false, &[42, 0, 0]);
            let canonical_small_min =
                from_sign_and_limbs(heap, true, &[SMALL_MIN.unsigned_abs(), 0]);

            // Small * Small overflow -> BigInt, then div back to Small!
            let sq = bigint_mul(heap, s_max, s_max).unwrap();
            let (q, r) = bigint_div_rem(heap, sq, s_max).unwrap();

            assert_eq!(back_to_max, s_max);
            assert_eq!(back_to_min, s_min);
            assert_eq!(neg_max_plus_1, s_min);
            assert_eq!(neg_zero, RawWord::small(0));
            assert_eq!(trailing_zeros, RawWord::small(42));
            assert_eq!(canonical_small_min, s_min);
            assert_eq!(from_u128(heap, SMALL_MAX as u128), s_max);
            let u128_max_plus_1 = from_u128(heap, (SMALL_MAX as u128) + 1);
            assert_eq!(
                to_i128_in_heap(heap, u128_max_plus_1),
                Some((SMALL_MAX as i128) + 1)
            );
            assert_eq!(q, s_max);
            assert_eq!(r, RawWord::small(0));

            let demoted = bigint_sub(heap, max_plus_1, max_plus_1).unwrap();
            (
                vec![
                    (max_plus_1, (SMALL_MAX as i128) + 1),
                    (min_minus_1, (SMALL_MIN as i128) - 1),
                    (neg_min, (SMALL_MAX as i128) + 1),
                    (abs_min, (SMALL_MAX as i128) + 1),
                    (sq, (SMALL_MAX as i128) * (SMALL_MAX as i128)),
                ],
                demoted,
            )
        })
        .unwrap();
    assert!(ov.is_none());
    assert_eq!(demoted_zero, RawWord::small(0));

    for (w, expected) in cases {
        assert_canonical_int(&mut owner, w, Some(expected));
        owner
            .with_heap_mut(|heap| {
                assert_eq!(to_i128_in_heap(heap, w), Some(expected));
            })
            .unwrap();
    }
}

#[test]
fn bigint_randomized_i128_and_knuth_d_multilimb_properties() {
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    let mut owner = RegionOwner::with_capacity(4096, 4096);

    for iter in 0..400 {
        // Focus half the cases near small-integer/`i64`/`i128` boundaries and half across full `i128`.
        let a: i128 = match iter % 4 {
            0 => (rng.next() as i64) as i128,
            1 => (rng.next_i128()) >> 10,
            2 => SMALL_MIN as i128 - (rng.next() & 0xFFFF) as i128,
            _ => rng.next_i128() >> 2,
        };
        let b: i128 = match iter % 3 {
            0 => ((rng.next() as i64) >> 12) as i128,
            1 => rng.next_i128() >> 65,
            _ => rng.next_i128() >> 4,
        };

        let ((ra, rb, sum, diff, prod, div_res, neg_a, abs_a), ov) = owner
            .with_heap_mut(|heap| {
                let ra = from_i128(heap, a);
                let rb = from_i128(heap, b);
                let sum = bigint_add(heap, ra, rb).unwrap();
                let diff = bigint_sub(heap, ra, rb).unwrap();
                let prod = bigint_mul(heap, ra, rb).unwrap();
                let div_res = if b == 0 {
                    assert_eq!(bigint_div_rem(heap, ra, rb), Err(HeapErr::BadArg));
                    None
                } else {
                    Some(bigint_div_rem(heap, ra, rb).unwrap())
                };
                let neg_a = bigint_neg(heap, ra).unwrap();
                let abs_a = bigint_abs(heap, ra).unwrap();
                (ra, rb, sum, diff, prod, div_res, neg_a, abs_a)
            })
            .unwrap();
        assert!(ov.is_none());

        assert_canonical_int(&mut owner, ra, Some(a));
        assert_canonical_int(&mut owner, rb, Some(b));
        if let Some(s) = a.checked_add(b) {
            assert_canonical_int(&mut owner, sum, Some(s));
        }
        if let Some(d) = a.checked_sub(b) {
            assert_canonical_int(&mut owner, diff, Some(d));
        }
        if let Some(p) = a.checked_mul(b) {
            assert_canonical_int(&mut owner, prod, Some(p));
        }
        assert_canonical_int(&mut owner, neg_a, a.checked_neg());
        assert_canonical_int(&mut owner, abs_a, a.checked_abs());

        if let Some((rq, rr)) = div_res {
            assert_canonical_int(&mut owner, rq, a.checked_div(b));
            assert_canonical_int(&mut owner, rr, a.checked_rem(b));

            // Algebraic division identity even for > 128-bit values:
            // `q * b + r == a`, `|r| < |b|`, and `r` matches sign of `a` (or 0).
            let ((recon, abs_r, abs_b, r_sign), _) = owner
                .with_heap_mut(|heap| {
                    let qb = bigint_mul(heap, rq, rb).unwrap();
                    let recon = bigint_add(heap, qb, rr).unwrap();
                    let abs_r = bigint_abs(heap, rr).unwrap();
                    let abs_b = bigint_abs(heap, rb).unwrap();
                    let r_sign = bigint_cmp_helper(heap, rr, RawWord::small(0));
                    (recon, abs_r, abs_b, r_sign)
                })
                .unwrap();
            assert!(
                r_sign == Ordering::Equal || r_sign == a.cmp(&0),
                "`rem` must be zero or match the dividend sign: a={a}, sign={r_sign:?}"
            );
            owner
                .with_turn_read(recon, |read, _| {
                    assert!(beam_eq_exact(*read, None, recon, ra));
                    assert_eq!(beam_cmp(*read, None, abs_r, abs_b, false), Ordering::Less);
                })
                .unwrap();
        }

        // Keep Young bounded across iterations.
        if owner.young_used() > 2048 {
            owner.young_top = 0;
            owner.young_mature_limit = 0;
        }
    }

    // Multi-limb Knuth Algorithm D (4-limb / 5-limb / 6-limb, including q_hat == B and add-back!)
    let mut owner_big = RegionOwner::with_capacity(8192, 4096);
    let ((), ov) = owner_big
        .with_heap_mut(|heap| {
            // Classic Knuth D add-back trigger vector (2^64-1 style top limbs)
            let u = from_sign_and_limbs(
                heap,
                false,
                &[1, 0, 0x8000_0000_0000_0000, 0x7FFF_FFFF_FFFF_FFFF, 1],
            );
            let v = from_sign_and_limbs(heap, true, &[u64::MAX, 0x7FFF_FFFF_FFFF_FFFF, 0]);
            let (q, r) = bigint_div_rem(heap, u, v).unwrap();
            let qb = bigint_mul(heap, q, v).unwrap();
            let recon = bigint_add(heap, qb, r).unwrap();
            let abs_r = bigint_abs(heap, r).unwrap();
            let abs_v = bigint_abs(heap, v).unwrap();
            let tmp_i64 = from_i64(heap, -42);
            assert_eq!(to_i64_in_heap(heap, tmp_i64), Some(-42));
            let _ = (u, recon, abs_r, abs_v);
            // Verify algebraic reconstruction via `bigint_sub(recon, u) == 0`
            assert_eq!(bigint_sub(heap, recon, u).unwrap(), RawWord::small(0));
            assert_eq!(bigint_cmp_helper(heap, abs_r, abs_v), Ordering::Less);
            // The remainder is zero or carries the dividend's sign (`u` is positive here).
            let r_sign = bigint_cmp_helper(heap, r, RawWord::small(0));
            assert!(r_sign == Ordering::Equal || r_sign == Ordering::Greater);

            // Randomized 256..512-bit divisions
            for _ in 0..80 {
                let u_limbs: Vec<u64> = (0..6).map(|_| rng.next()).collect();
                let v_limbs: Vec<u64> = (0..3).map(|_| rng.next()).collect();
                let neg_u = (rng.next() & 1) == 1;
                let neg_v = (rng.next() & 1) == 1;
                let bu = from_sign_and_limbs(heap, neg_u, &u_limbs);
                let bv = from_sign_and_limbs(heap, neg_v, &v_limbs);
                if bv == RawWord::small(0) {
                    continue;
                }
                let (bq, br) = bigint_div_rem(heap, bu, bv).unwrap();
                let bqb = bigint_mul(heap, bq, bv).unwrap();
                let brecon = bigint_add(heap, bqb, br).unwrap();
                assert_eq!(bigint_sub(heap, brecon, bu).unwrap(), RawWord::small(0));
                let b_abs_r = bigint_abs(heap, br).unwrap();
                let b_abs_v = bigint_abs(heap, bv).unwrap();
                assert_eq!(bigint_cmp_helper(heap, b_abs_r, b_abs_v), Ordering::Less);
                // The remainder is zero or carries the dividend's sign.
                let r_sign = bigint_cmp_helper(heap, br, RawWord::small(0));
                let u_sign = if neg_u {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
                assert!(r_sign == Ordering::Equal || r_sign == u_sign);
            }
        })
        .unwrap();
    assert!(ov.is_none());
}

fn bigint_cmp_helper(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> Ordering {
    let diff = bigint_sub(heap, a, b).unwrap();
    if diff == RawWord::small(0) {
        return Ordering::Equal;
    }
    if let Some(s) = diff.as_small() {
        return s.cmp(&0);
    }
    let tail = heap.object_tail(diff, TAG_BOXED).unwrap();
    if RawWord::big_int_is_negative(tail[0].0) {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

#[test]
fn bigint_twos_complement_bitwise_and_shifts() {
    let mut owner = RegionOwner::with_capacity(1024, 1024);
    let mut rng = XorShift64(0xCAFE_BABE_1234_5678);

    owner
        .with_heap_mut(|heap| {
            // `-17 band 30 == 14`
            let r1 = bigint_band(heap, RawWord::small(-17), RawWord::small(30)).unwrap();
            assert_eq!(r1, RawWord::small(14));

            // `(-1 bsl 70) bsr 10 == -(1 << 60) == SMALL_MIN` (must demote back to Small!)
            let neg1_shl70 = bigint_bsl_i64(heap, RawWord::small(-1), 70).unwrap();
            assert_eq!(neg1_shl70.tag(), TAG_BOXED);
            let demoted_min = bigint_bsr_i64(heap, neg1_shl70, 10).unwrap();
            assert_eq!(demoted_min, RawWord::small(SMALL_MIN));

            // `-5 bsr 1 == -3`, `-5 bsr 100 == -1`, `5 bsr 100 == 0`
            assert_eq!(
                bigint_bsr_i64(heap, RawWord::small(-5), 1).unwrap(),
                RawWord::small(-3)
            );
            assert_eq!(
                bigint_bsr_i64(heap, RawWord::small(-5), 100).unwrap(),
                RawWord::small(-1)
            );
            assert_eq!(
                bigint_bsr_i64(heap, RawWord::small(5), 100).unwrap(),
                RawWord::small(0)
            );

            // Negative shift amounts reverse direction (`8 bsl -2 == 2`, `8 bsr -2 == 32`).
            assert_eq!(
                bigint_bsl(heap, RawWord::small(8), RawWord::small(-2)).unwrap(),
                RawWord::small(2)
            );
            assert_eq!(
                bigint_bsr(heap, RawWord::small(8), RawWord::small(-2)).unwrap(),
                RawWord::small(32)
            );

            // `0 bsl (1 bsl 100) == 0`, `1 bsr (1 bsl 100) == 0`, `-1 bsr (1 bsl 100) == -1`
            let huge_shift = bigint_bsl_i64(heap, RawWord::small(1), 100).unwrap();
            assert_eq!(
                bigint_bsl(heap, RawWord::small(0), huge_shift).unwrap(),
                RawWord::small(0)
            );
            assert_eq!(
                bigint_bsr(heap, RawWord::small(1), huge_shift).unwrap(),
                RawWord::small(0)
            );
            assert_eq!(
                bigint_bsr(heap, RawWord::small(-1), huge_shift).unwrap(),
                RawWord::small(-1)
            );
            // `1 bsl (1 bsl 60)` -> `SystemLimit`
            let limit_shift = from_u64(heap, 1u64 << 60);
            assert_eq!(
                bigint_bsl(heap, RawWord::small(1), limit_shift),
                Err(HeapErr::SystemLimit)
            );

            // Randomized `i128` equivalence & De Morgan's laws for multi-limb two's complement
            for _ in 0..200 {
                let a = rng.next_i128() >> 4;
                let b = rng.next_i128() >> 4;
                let wa = from_i128(heap, a);
                let wb = from_i128(heap, b);

                let w_and = bigint_band(heap, wa, wb).unwrap();
                let w_or = bigint_bor(heap, wa, wb).unwrap();
                let w_xor = bigint_bxor(heap, wa, wb).unwrap();
                let w_not_a = bigint_bnot(heap, wa).unwrap();
                let w_not_b = bigint_bnot(heap, wb).unwrap();

                assert_eq!(to_i128_in_heap(heap, w_and), Some(a & b));
                assert_eq!(to_i128_in_heap(heap, w_or), Some(a | b));
                assert_eq!(to_i128_in_heap(heap, w_xor), Some(a ^ b));
                assert_eq!(to_i128_in_heap(heap, w_not_a), Some(!a));

                // De Morgan: `bnot (a band b) == (bnot a) bor (bnot b)`
                let lhs = bigint_bnot(heap, w_and).unwrap();
                let rhs = bigint_bor(heap, w_not_a, w_not_b).unwrap();
                assert_eq!(bigint_sub(heap, lhs, rhs).unwrap(), RawWord::small(0));
            }
        })
        .unwrap();
}

#[test]
fn bigint_lossless_f64_conversion_and_comparison() {
    let mut owner = RegionOwner::with_capacity(512, 512);
    let (
        (
            p58,
            p58_plus_1,
            f_p58,
            p100,
            p100_plus_1,
            p100_minus_1,
            f_p100,
            fmax_below,
            fmax_over,
            p1024,
            tie_even,
            tie_odd,
        ),
        ov,
    ) = owner
        .with_heap_mut(|heap| {
            let p58 = RawWord::small(1i64 << 58);
            let p58_plus_1 = RawWord::small((1i64 << 58) + 1);
            let f_p58 = heap.alloc_float((1u64 << 58) as f64);

            let p100 = bigint_bsl_i64(heap, RawWord::small(1), 100).unwrap();
            let p100_plus_1 = bigint_add(heap, p100, RawWord::small(1)).unwrap();
            let p100_minus_1 = bigint_sub(heap, p100, RawWord::small(1)).unwrap();
            let f_p100 = heap.alloc_float(2.0f64.powi(100));

            // Exact `f64::MAX` rounding boundary:
            // `Fmax_int = ((1 << 53) - 1) << (1023 - 52)`
            let mant_max = from_u64(heap, (1u64 << 53) - 1);
            let fmax_int = bigint_bsl_i64(heap, mant_max, 1023 - 52).unwrap();
            let half_ulp = bigint_bsl_i64(heap, RawWord::small(1), 970).unwrap();
            let fmax_half = bigint_add(heap, fmax_int, half_ulp).unwrap();
            let fmax_below = bigint_sub(heap, fmax_half, RawWord::small(1)).unwrap();
            let p1024 = bigint_bsl_i64(heap, RawWord::small(1), 1024).unwrap();

            // IEEE-754 tie-to-even at 2^53:
            let tie_even = from_u64(heap, (1u64 << 53) + 1);
            let tie_odd = from_u64(heap, (1u64 << 53) + 3);

            (
                p58,
                p58_plus_1,
                f_p58,
                p100,
                p100_plus_1,
                p100_minus_1,
                f_p100,
                fmax_below,
                fmax_half,
                p1024,
                tie_even,
                tie_odd,
            )
        })
        .unwrap();
    // The `TurnRead` comparisons below resolve only young/old/literal slices, so this
    // fixture's precondition is that no operand spilled into `OverflowScratch`.
    assert!(ov.is_none());

    owner
        .with_turn_read(RawWord::nil(), |read, _| {
            assert_eq!(beam_cmp(*read, None, p58, f_p58, false), Ordering::Equal);
            assert!(beam_eq_arith(*read, None, p58, f_p58));
            assert!(!beam_eq_exact(*read, None, p58, f_p58));
            assert_eq!(beam_cmp(*read, None, p58, f_p58, true), Ordering::Less);

            // `(1 << 58) + 1 > float(1 << 58)`!
            assert_eq!(
                beam_cmp(*read, None, p58_plus_1, f_p58, false),
                Ordering::Greater
            );
            assert!(!beam_eq_arith(*read, None, p58_plus_1, f_p58));

            // 100-bit `BigInt` vs `2.0^100`
            assert_eq!(beam_cmp(*read, None, p100, f_p100, false), Ordering::Equal);
            assert!(beam_eq_arith(*read, None, p100, f_p100));
            assert_eq!(
                beam_cmp(*read, None, p100_plus_1, f_p100, false),
                Ordering::Greater
            );
            assert_eq!(
                beam_cmp(*read, None, p100_minus_1, f_p100, false),
                Ordering::Less
            );

            assert_eq!(bigint_to_f64(read, read.brand(fmax_below)), Some(f64::MAX));
            assert_eq!(bigint_to_f64(read, read.brand(fmax_over)), None);
            assert_eq!(bigint_to_f64(read, read.brand(p1024)), None);
            assert_eq!(
                bigint_to_f64(read, read.brand(tie_even)),
                Some((1u64 << 53) as f64)
            );
            assert_eq!(
                bigint_to_f64(read, read.brand(tie_odd)),
                Some(((1u64 << 53) + 4) as f64)
            );
        })
        .unwrap();

    owner
        .with_heap_mut(|heap| {
            assert_eq!(bigint_to_f64_in_heap(heap, p1024).unwrap(), None);
            assert_eq!(
                bigint_to_f64_in_heap(heap, fmax_below).unwrap(),
                Some(f64::MAX)
            );
        })
        .unwrap();
}

#[test]
fn bigint_survives_overflow_spill_minor_gc_old_promotion_and_cross_actor_copy() {
    // Tiny Young (`6` words) so the second BigInt spills to `OverflowScratch`.
    let mut owner = RegionOwner::with_capacity(6, 32);
    let expected_limbs = vec![0xDEAD_BEEF_CAFE_BABEu64, 0x1122_3344_5566_7788u64, 0x99AA];

    let (root, ov) = owner
        .with_heap_mut(|heap| {
            // 1 + 3 = 4 words -> fits in Young[0..4]
            let b_young = from_sign_and_limbs(heap, false, &expected_limbs);
            assert_eq!(b_young.ptr_space(), SPACE_YOUNG);
            // 1 + 3 = 4 words -> Young only has 2 words left -> spills to `OverflowScratch`!
            let b_ov = from_sign_and_limbs(heap, true, &expected_limbs);
            assert_eq!(b_ov.tag(), TAG_OVERFLOW);
            // Tuple2 also spills to `OverflowScratch`!
            heap.alloc_tuple2(b_young, b_ov)
        })
        .unwrap();
    assert!(ov.is_some());

    let mut roots = [root];
    let stats1 = owner.collect_minor(&mut roots, ov.as_ref());
    assert_eq!(stats1.copied_young_words, 4);
    assert_eq!(stats1.materialized_overflow_words, 7); // 4 (b_ov) + 3 (tuple2)
    assert_eq!(roots[0].ptr_space(), SPACE_YOUNG);

    // Second Minor GC promotes everything into `SPACE_OLD`!
    let stats2 = owner.collect_minor(&mut roots, None);
    assert_eq!(stats2.promoted_old_words, 11);
    assert_eq!(roots[0].ptr_space(), SPACE_OLD);

    // Copy into a second actor's `RegionOwner` via `copy_term_from`.
    let mut receiver = RegionOwner::with_capacity(32, 32);
    let copied = receiver.copy_term_from(&mut owner, roots[0]);
    assert_eq!(copied.ptr_space(), SPACE_YOUNG);

    receiver
        .with_turn_read(copied, |read, bw| {
            let e1 = read.tuple_element_1based(bw, 1).unwrap();
            let e2 = read.tuple_element_1based(bw, 2).unwrap();
            assert_eq!(
                read_bigint_limbs(read, e1),
                Some((false, expected_limbs.clone()))
            );
            assert_eq!(
                read_bigint_limbs(read, e2),
                Some((true, expected_limbs.clone()))
            );
            // Verify header layout has `HDR_BIG_INT`
            let hdr = read.space_slice(e1.raw().0)[e1.raw().ptr_index()].0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_BIG_INT);
        })
        .unwrap();
}

#[test]
fn compare_deep_10000_element_lists_and_tuples_without_stack_overflow() {
    const DEPTH: usize = 10_000;
    // Two equal list chains (2 words each) + two unequal + two equal tuple chains
    // (3 words each): `2 * 4 + 2 * 3 = 14` words per level.
    let mut owner = RegionOwner::with_capacity(DEPTH * 15, 128);

    let ((list_a, list_a_dup, list_b, tup_a, tup_a_dup, tup_b), ov) = owner
        .with_heap_mut(|heap| {
            // Deeply nested lists `[[[[1]]]]` vs `[[[[2]]]]` (depth 10,000!)
            let mut la = RawWord::small(1);
            let mut la_dup = RawWord::small(1);
            let mut lb = RawWord::small(2);
            for _ in 0..DEPTH {
                la = heap.alloc_cons(la, RawWord::nil());
                la_dup = heap.alloc_cons(la_dup, RawWord::nil());
                lb = heap.alloc_cons(lb, RawWord::nil());
            }

            // Deeply nested 10,000-element tuple chain `{0, {1, ...}}`
            let mut ta = RawWord::small(100);
            let mut ta_dup = RawWord::small(100);
            let mut tb = RawWord::small(200);
            for i in (0..DEPTH).rev() {
                let k = RawWord::small(i as i64);
                ta = heap.alloc_tuple2(k, ta);
                ta_dup = heap.alloc_tuple2(k, ta_dup);
                tb = heap.alloc_tuple2(k, tb);
            }
            (la, la_dup, lb, ta, ta_dup, tb)
        })
        .unwrap();
    assert!(ov.is_none());

    owner
        .with_turn_read(RawWord::nil(), |read, _| {
            // Positive equality must hold across independently allocated, structurally
            // equal chains, not just the identity path on one shared root.
            assert!(beam_eq_exact(*read, None, list_a, list_a_dup));
            assert!(!beam_eq_exact(*read, None, list_a, list_b));
            assert_eq!(beam_cmp(*read, None, list_a, list_b, false), Ordering::Less);
            assert_eq!(
                beam_cmp(*read, None, list_b, list_a, true),
                Ordering::Greater
            );

            assert!(beam_eq_exact(*read, None, tup_a, tup_a_dup));
            assert!(!beam_eq_exact(*read, None, tup_a, tup_b));
            assert_eq!(beam_cmp(*read, None, tup_a, tup_b, false), Ordering::Less);
            assert_eq!(beam_cmp(*read, None, tup_b, tup_a, true), Ordering::Greater);
        })
        .unwrap();
}

#[test]
fn compare_otp29_total_ordering_maps_bitstrings_atoms_and_live_erl_differential() {
    let atoms = AtomTable::with_bootstrap();
    let atom_zebra = atoms.intern("zebra");
    let atom_alpha = atoms.intern("alpha");
    // Notice `atom_zebra` was interned BEFORE `atom_alpha`, so `atom_zebra < atom_alpha` by index,
    // while `"alpha" < "zebra"` lexicographically!
    assert!(atom_zebra < atom_alpha);

    let mut owner = RegionOwner::with_capacity(2048, 512);
    let (
        (
            pos_zero,
            neg_zero,
            one_int,
            one_float,
            ref1,
            fun1,
            port1,
            pid1,
            tup0,
            tup1,
            map_int_key,
            map_float_key,
            map_neg_zero_key,
            map_pos_zero_key,
            map_int_val,
            map_float_val,
            hamt_a,
            hamt_b,
            nil_w,
            cons_w,
            improper_cons,
            bs_1_3,
            bs_1_4,
            bs_0_4,
            bs_2_4,
            big_pos,
        ),
        ov,
    ) = owner
        .with_heap_mut(|heap| {
            let pos_zero = heap.alloc_float(0.0);
            let neg_zero = heap.alloc_float(-0.0);
            let one_int = RawWord::small(1);
            let one_float = heap.alloc_float(1.0);
            let ref1 = heap.alloc_local_ref(1);
            let fun1 = heap.alloc_closure(0, 0x1234, &[RawWord::small(7)]);
            let port1 = RawWord::port(1, 0);
            let pid1 = RawWord::pid(1, 0);
            let tup0 = RawWord::EMPTY_TUPLE;
            let tup1 = heap.alloc_tuple(&[RawWord::small(1)]);

            let map_int_key =
                alloc_flatmap_pairs_raw(heap, &[(one_int, RawWord::atom(atom_alpha))]).unwrap();
            let map_float_key =
                alloc_flatmap_pairs_raw(heap, &[(one_float, RawWord::atom(atom_alpha))]).unwrap();
            let map_neg_zero_key =
                alloc_flatmap_pairs_raw(heap, &[(neg_zero, RawWord::atom(atom_alpha))]).unwrap();
            let map_pos_zero_key =
                alloc_flatmap_pairs_raw(heap, &[(pos_zero, RawWord::atom(atom_alpha))]).unwrap();
            let map_int_val = alloc_flatmap_pairs_raw(heap, &[(one_int, one_int)]).unwrap();
            let map_float_val = alloc_flatmap_pairs_raw(heap, &[(one_int, one_float)]).unwrap();

            let mut hamt_a = alloc_flatmap_pairs_raw(heap, &[]).unwrap();
            for k in 1..=36i64 {
                hamt_a = map_put_raw(heap, None, hamt_a, RawWord::small(k), RawWord::small(k * 2))
                    .unwrap();
            }
            let hamt_b =
                map_put_raw(heap, None, hamt_a, RawWord::small(36), RawWord::small(999)).unwrap();

            let nil_w = RawWord::nil();
            let cons_w = heap.alloc_cons(RawWord::small(1), RawWord::nil());
            let improper_cons = heap.alloc_cons(RawWord::small(1), RawWord::atom(atom_alpha));

            // Bitstrings: `<<1:3>>` (`001`), `<<1:4>>` (`0001`), `<<0:4>>` (`0000`), `<<2:4>>` (`0010`)
            let bin_001 = alloc_binary_raw(heap, &[0b0010_0000]);
            let bs_1_3 = sub_bitstring_slice_raw(heap, bin_001, 0, 3).unwrap();
            let bin_0001 = alloc_binary_raw(heap, &[0b0001_0000]);
            let bs_1_4 = sub_bitstring_slice_raw(heap, bin_0001, 0, 4).unwrap();
            let bin_0000 = alloc_binary_raw(heap, &[0b0000_0000]);
            let bs_0_4 = sub_bitstring_slice_raw(heap, bin_0000, 0, 4).unwrap();
            let bs_2_4 = sub_bitstring_slice_raw(heap, bin_001, 0, 4).unwrap();

            let big_pos = bigint_bsl_i64(heap, RawWord::small(1), 70).unwrap();

            (
                pos_zero,
                neg_zero,
                one_int,
                one_float,
                ref1,
                fun1,
                port1,
                pid1,
                tup0,
                tup1,
                map_int_key,
                map_float_key,
                map_neg_zero_key,
                map_pos_zero_key,
                map_int_val,
                map_float_val,
                hamt_a,
                hamt_b,
                nil_w,
                cons_w,
                improper_cons,
                bs_1_3,
                bs_1_4,
                bs_0_4,
                bs_2_4,
                big_pos,
            )
        })
        .unwrap();
    assert!(ov.is_none());

    owner
        .with_turn_read(RawWord::nil(), |read, _| {
            // Fast-path probe check
            assert!(beam_eq_exact_probe(*read, one_int, one_int));
            assert!(!beam_eq_exact_probe(*read, one_int, one_float));
            assert!(!beam_eq_exact_probe(*read, pos_zero, neg_zero));
            assert!(beam_eq_arith(*read, None, pos_zero, neg_zero));

            // Global rank chain:
            // Number < Atom < Reference < Fun < Port < Pid < Tuple < Map < Nil < Cons < Bitstring
            let ranked = [
                big_pos,
                RawWord::atom(atom_alpha),
                ref1,
                fun1,
                port1,
                pid1,
                tup0,
                map_int_key,
                nil_w,
                cons_w,
                bs_1_3,
            ];
            for w in ranked.windows(2) {
                assert_eq!(beam_cmp(*read, None, w[0], w[1], false), Ordering::Less);
                assert_eq!(beam_cmp(*read, None, w[1], w[0], false), Ordering::Greater);
            }

            // Atom UTF-8 ordering vs index ordering
            assert_eq!(
                beam_cmp(
                    *read,
                    Some(&atoms),
                    RawWord::atom(atom_alpha),
                    RawWord::atom(atom_zebra),
                    false
                ),
                Ordering::Less
            );

            // Tuple arity first: `{}` < `{1}`
            assert_eq!(beam_cmp(*read, None, tup0, tup1, false), Ordering::Less);

            // Improper list `[1 | alpha] < [1]` (`Atom < Nil`)
            assert_eq!(
                beam_cmp(*read, None, improper_cons, cons_w, false),
                Ordering::Less
            );

            // Maps: keys use exact order even under `<` / `==`; values follow `exact` flag!
            assert_eq!(
                beam_cmp(*read, None, map_int_key, map_float_key, false),
                Ordering::Less
            );
            assert_eq!(
                beam_cmp(*read, None, map_neg_zero_key, map_pos_zero_key, false),
                Ordering::Less
            );
            assert!(!beam_eq_arith(*read, None, map_int_key, map_float_key));
            assert!(!beam_eq_arith(
                *read,
                None,
                map_neg_zero_key,
                map_pos_zero_key
            ));
            assert!(beam_eq_arith(*read, None, map_int_val, map_float_val));
            assert!(!beam_eq_exact(*read, None, map_int_val, map_float_val));
            assert_eq!(
                beam_cmp(*read, None, map_int_val, map_float_val, false),
                Ordering::Equal
            );
            assert_eq!(
                beam_cmp(*read, None, map_int_val, map_float_val, true),
                Ordering::Less
            );
            assert_eq!(beam_cmp(*read, None, hamt_a, hamt_b, false), Ordering::Less);

            // Bitstrings: `<<1:3>> > <<1:4>>`, `<<1:3>> > <<0:4>>`, `<<1:3>> < <<2:4>>`
            assert_eq!(
                beam_cmp(*read, None, bs_1_3, bs_1_4, false),
                Ordering::Greater
            );
            assert_eq!(
                beam_cmp(*read, None, bs_1_3, bs_0_4, false),
                Ordering::Greater
            );
            assert_eq!(beam_cmp(*read, None, bs_1_3, bs_2_4, false), Ordering::Less);

            // Live differential oracle against pinned OTP 29 `erl`! Each field is named
            // after the Erlang expression at the same position, so a mismatch names the
            // differing operation.
            let erl_out = run_erl(
                "io:format(\"~p,~p,~p,~p,~p,~p,~p,~p,~p,~p,~p,~p\", [\
                 0.0 =:= -0.0, \
                 0.0 == -0.0, \
                 (1 bsl 58) + 1 == float(1 bsl 58), \
                 (1 bsl 58) + 1 > float(1 bsl 58), \
                 -17 band 30, \
                 (-1 bsl 70) bsr 11, \
                 #{1 => a} < #{1.0 => a}, \
                 #{1 => 1} == #{1 => 1.0}, \
                 #{1 => 1} =:= #{1 => 1.0}, \
                 <<1:3>> < <<1:4>>, \
                 <<1:3>> < <<2:4>>, \
                 [1 | alpha] < [1]\
                 ]), halt().",
            );
            let mut dream_fields: Vec<(&str, String)> = Vec::new();
            dream_fields.push((
                "0.0 =:= -0.0",
                beam_eq_exact(*read, None, pos_zero, neg_zero).to_string(),
            ));
            dream_fields.push((
                "0.0 == -0.0",
                beam_eq_arith(*read, None, pos_zero, neg_zero).to_string(),
            ));
            let mut f58_owner = RegionOwner::with_capacity(8, 8);
            let (f58_word, _) = f58_owner
                .with_heap_mut(|h| h.alloc_float((1u64 << 58) as f64))
                .unwrap();
            f58_owner
                .with_turn_read(RawWord::nil(), |tr, _| {
                    dream_fields.push((
                        "(1 bsl 58) + 1 == float(1 bsl 58)",
                        beam_eq_arith(*tr, None, RawWord::small((1i64 << 58) + 1), f58_word)
                            .to_string(),
                    ));
                    dream_fields.push((
                        "(1 bsl 58) + 1 > float(1 bsl 58)",
                        (beam_cmp(*tr, None, RawWord::small((1i64 << 58) + 1), f58_word, false)
                            == Ordering::Greater)
                            .to_string(),
                    ));
                })
                .unwrap();
            let mut op_owner = RegionOwner::with_capacity(32, 32);
            let ((band_res, bsr_res), _) = op_owner
                .with_heap_mut(|h| {
                    let b = bigint_band(h, RawWord::small(-17), RawWord::small(30)).unwrap();
                    let s1 = bigint_bsl_i64(h, RawWord::small(-1), 70).unwrap();
                    let s2 = bigint_bsr_i64(h, s1, 11).unwrap();
                    (b, s2)
                })
                .unwrap();
            dream_fields.push(("-17 band 30", band_res.as_small().unwrap().to_string()));
            dream_fields.push((
                "(-1 bsl 70) bsr 11",
                bsr_res.as_small().unwrap().to_string(),
            ));
            dream_fields.push((
                "#{1 => a} < #{1.0 => a}",
                (beam_cmp(*read, None, map_int_key, map_float_key, false) == Ordering::Less)
                    .to_string(),
            ));
            dream_fields.push((
                "#{1 => 1} == #{1 => 1.0}",
                beam_eq_arith(*read, None, map_int_val, map_float_val).to_string(),
            ));
            dream_fields.push((
                "#{1 => 1} =:= #{1 => 1.0}",
                beam_eq_exact(*read, None, map_int_val, map_float_val).to_string(),
            ));
            dream_fields.push((
                "<<1:3>> < <<1:4>>",
                (beam_cmp(*read, None, bs_1_3, bs_1_4, false) == Ordering::Less).to_string(),
            ));
            dream_fields.push((
                "<<1:3>> < <<2:4>>",
                (beam_cmp(*read, None, bs_1_3, bs_2_4, false) == Ordering::Less).to_string(),
            ));
            dream_fields.push((
                "[1 | alpha] < [1]",
                (beam_cmp(*read, Some(&atoms), improper_cons, cons_w, false) == Ordering::Less)
                    .to_string(),
            ));

            let joined = dream_fields
                .iter()
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>()
                .join(",");
            assert_eq!(
                joined, erl_out,
                "differential oracle mismatch; DREAM field values: {dream_fields:?}"
            );
        })
        .unwrap();
}

#[test]
fn regression_closures_refs_and_external_ids_compare_by_value_not_heap_pointer() {
    let atoms = AtomTable::with_bootstrap();
    // Intern `zzz_mod` BEFORE `aaa_mod` so `zzz_mod` has a smaller `atom_idx` than `aaa_mod`,
    // while `"aaa_mod" < "zzz_mod"` in OTP 29 UTF-8 order!
    let mod_zzz = atoms.intern("zzz_mod");
    let mod_aaa = atoms.intern("aaa_mod");
    let fun_f = atoms.intern("f");
    let fun_g = atoms.intern("g");
    assert!(mod_zzz < mod_aaa);

    let mut owner = RegionOwner::with_capacity(512, 512);
    let (
        (
            ref1_first,
            ref2_young,
            ref1_dup,
            map_refs_ab,
            map_refs_ba,
            local_fun_1,
            local_fun_1_dup,
            local_fun_1_flt,
            local_fun_2,
            ext_fun_zzz,
            ext_fun_aaa_f1,
            ext_fun_aaa_f1_dup,
            ext_fun_aaa_f2,
            ext_fun_aaa_g1,
        ),
        ov,
    ) = owner
        .with_heap_mut(|heap| {
            let r1_a = heap.alloc_local_ref(1);
            let r2 = heap.alloc_local_ref(2);
            let r1_b = heap.alloc_local_ref(1);

            // Maps with two LocalRef keys at reversed heap addresses (`r1_a < r2` vs `r2 < r1_b`).
            let m_ab = alloc_flatmap_pairs_raw(
                heap,
                &[(r1_a, RawWord::small(10)), (r2, RawWord::small(20))],
            )
            .unwrap();
            let m_ba = alloc_flatmap_pairs_raw(
                heap,
                &[(r1_b, RawWord::small(10)), (r2, RawWord::small(20))],
            )
            .unwrap();

            let packed_local = (3u64 << 32) | (mod_aaa as u64);
            let f_one_a = heap.alloc_closure(0, packed_local, &[RawWord::small(1)]);
            let f_one_b = heap.alloc_closure(0, packed_local, &[RawWord::small(1)]);
            let one_flt = heap.alloc_float(1.0);
            let f_one_flt = heap.alloc_closure(0, packed_local, &[one_flt]);
            let f_two = heap.alloc_closure(0, packed_local, &[RawWord::small(2)]);

            let ef_zzz = heap.alloc_closure(
                CLOSURE_FLAG_EXT_FUN,
                ((mod_zzz as u64) << 32) | (fun_f as u64),
                &[RawWord::small(1)],
            );
            let ef_aaa_f1 = heap.alloc_closure(
                CLOSURE_FLAG_EXT_FUN,
                ((mod_aaa as u64) << 32) | (fun_f as u64),
                &[RawWord::small(1)],
            );
            let ef_aaa_f1_dup = heap.alloc_closure(
                CLOSURE_FLAG_EXT_FUN,
                ((mod_aaa as u64) << 32) | (fun_f as u64),
                &[RawWord::small(1)],
            );
            let ef_aaa_f2 = heap.alloc_closure(
                CLOSURE_FLAG_EXT_FUN,
                ((mod_aaa as u64) << 32) | (fun_f as u64),
                &[RawWord::small(2)],
            );
            let ef_aaa_g1 = heap.alloc_closure(
                CLOSURE_FLAG_EXT_FUN,
                ((mod_aaa as u64) << 32) | (fun_g as u64),
                &[RawWord::small(1)],
            );

            (
                r1_a,
                r2,
                r1_b,
                m_ab,
                m_ba,
                f_one_a,
                f_one_b,
                f_one_flt,
                f_two,
                ef_zzz,
                ef_aaa_f1,
                ef_aaa_f1_dup,
                ef_aaa_f2,
                ef_aaa_g1,
            )
        })
        .unwrap();
    assert!(ov.is_none());

    // Promote `ref1_first` across TWO Minor GCs into `SPACE_OLD`, then allocate a fresh `ref(2)`
    // in `SPACE_YOUNG` at index 0 so `ref1_old.0 > ref2_fresh.0` numerically as raw pointers!
    let mut gc_roots = [
        ref1_first,
        ref2_young,
        ref1_dup,
        map_refs_ab,
        map_refs_ba,
        local_fun_1,
        local_fun_1_dup,
        local_fun_1_flt,
        local_fun_2,
        ext_fun_zzz,
        ext_fun_aaa_f1,
        ext_fun_aaa_f1_dup,
        ext_fun_aaa_f2,
        ext_fun_aaa_g1,
    ];
    owner.collect_minor(&mut gc_roots, None);
    owner.collect_minor(&mut gc_roots, None);
    assert_eq!(gc_roots[0].ptr_space(), SPACE_OLD);

    let (ref2_fresh_young, _) = owner.with_heap_mut(|h| h.alloc_local_ref(2)).unwrap();
    assert_eq!(ref2_fresh_young.ptr_space(), SPACE_YOUNG);
    assert!(
        gc_roots[0].0 > ref2_fresh_young.0,
        "raw pointer of Old ref(1) is larger than Young ref(2)"
    );

    let [
        ref1_old,
        _ref2_old,
        ref1_dup,
        map_refs_ab,
        map_refs_ba,
        local_fun_1,
        local_fun_1_dup,
        local_fun_1_flt,
        local_fun_2,
        ext_fun_zzz,
        ext_fun_aaa_f1,
        ext_fun_aaa_f1_dup,
        ext_fun_aaa_f2,
        ext_fun_aaa_g1,
    ] = gc_roots;

    let ((map_fun_int, map_fun_flt), _) = owner
        .with_heap_mut(|h| {
            let mi = alloc_flatmap_pairs_raw(h, &[(local_fun_1, RawWord::small(1))]).unwrap();
            let mf = alloc_flatmap_pairs_raw(h, &[(local_fun_1_flt, RawWord::small(1))]).unwrap();
            (mi, mf)
        })
        .unwrap();

    owner
        .with_turn_read(RawWord::nil(), |read, _| {
            // `LocalRef` equality & ordering must be independent of heap address and generation!
            assert_ne!(ref1_old.0, ref1_dup.0);
            assert!(beam_eq_exact(*read, None, ref1_old, ref1_dup));
            assert!(beam_eq_arith(*read, None, ref1_old, ref1_dup));
            assert_eq!(
                beam_cmp(*read, None, ref1_old, ref1_dup, false),
                Ordering::Equal
            );
            assert_eq!(
                beam_cmp(*read, None, ref1_old, ref1_dup, true),
                Ordering::Equal
            );
            assert_eq!(
                beam_cmp(*read, None, ref1_old, ref2_fresh_young, false),
                Ordering::Less
            );

            // Maps with equal `LocalRef` keys at different heap addresses must compare equal!
            assert!(beam_eq_exact(*read, None, map_refs_ab, map_refs_ba));
            assert!(beam_eq_arith(*read, None, map_refs_ab, map_refs_ba));

            // `LocalFun` heap-copy independence & environment `==` vs `=:=`
            assert_ne!(local_fun_1.0, local_fun_1_dup.0);
            assert!(beam_eq_exact(*read, None, local_fun_1, local_fun_1_dup));
            assert!(beam_eq_arith(*read, None, local_fun_1, local_fun_1_dup));
            assert_eq!(
                beam_cmp(*read, Some(&atoms), local_fun_1, local_fun_1_dup, false),
                Ordering::Equal
            );

            assert!(beam_eq_arith(*read, None, local_fun_1, local_fun_1_flt));
            assert!(!beam_eq_exact(*read, None, local_fun_1, local_fun_1_flt));
            assert_eq!(
                beam_cmp(*read, Some(&atoms), local_fun_1, local_fun_1_flt, false),
                Ordering::Equal
            );
            assert_eq!(
                beam_cmp(*read, Some(&atoms), local_fun_1, local_fun_1_flt, true),
                Ordering::Less
            );
            assert_eq!(
                beam_cmp(*read, Some(&atoms), local_fun_1, local_fun_2, false),
                Ordering::Less
            );
            assert_eq!(
                beam_cmp(*read, Some(&atoms), map_fun_int, map_fun_flt, false),
                Ordering::Less
            );

            // `LocalFun < ExternalFun`, and `ExternalFun` sorts by `(Mod_UTF8, Fun_UTF8, Arity)`!
            assert!(beam_eq_exact(
                *read,
                None,
                ext_fun_aaa_f1,
                ext_fun_aaa_f1_dup
            ));
            assert!(beam_eq_arith(
                *read,
                None,
                ext_fun_aaa_f1,
                ext_fun_aaa_f1_dup
            ));
            assert_eq!(
                beam_cmp(*read, Some(&atoms), local_fun_2, ext_fun_aaa_f1, false),
                Ordering::Less
            );
            assert_eq!(
                beam_cmp(*read, Some(&atoms), ext_fun_aaa_f1, ext_fun_zzz, false),
                Ordering::Less
            );
            assert_eq!(
                beam_cmp(*read, Some(&atoms), ext_fun_aaa_f1, ext_fun_aaa_f2, false),
                Ordering::Less
            );
            assert_eq!(
                beam_cmp(*read, Some(&atoms), ext_fun_aaa_f2, ext_fun_aaa_g1, false),
                Ordering::Less
            );

            // Verify live against OTP 29 `erl`!
            let erl_out = run_erl(
                "ZMod = list_to_atom(\"zzz_mod\"), \
                 AMod = list_to_atom(\"aaa_mod\"), \
                 Mk = fun(Y) -> fun(X) -> X + Y end end, \
                 C1 = Mk(1), C1Dup = Mk(1), CFlt = Mk(1.0), C2 = Mk(2), \
                 EF_Z = erlang:make_fun(ZMod, f, 1), \
                 EF_A1 = erlang:make_fun(AMod, f, 1), \
                 EF_A2 = erlang:make_fun(AMod, f, 2), \
                 EF_Ag1 = erlang:make_fun(AMod, g, 1), \
                 io:format(\"~p,~p,~p,~p,~p,~p,~p,~p,~p\", [\
                     C1 == C1Dup, C1 =:= C1Dup, C1 == CFlt, C1 =:= CFlt, \
                     #{C1 => 1} < #{CFlt => 1}, C2 < EF_A1, \
                     EF_A1 < EF_Z, EF_A1 < EF_A2, EF_A2 < EF_Ag1\
                 ]), halt().",
            );
            assert_eq!(erl_out, "true,true,true,false,true,true,true,true,true");
        })
        .unwrap();

    // Verify `HDR_EXTERNAL_ID` (`ExtRef`, `ExtPort`, `ExtPid`) places in its OTP type rank!
    let mut ext_owner = RegionOwner::with_capacity(64, 64);
    ext_owner.young[0] = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, 2, 1).0); // ExtRef
    ext_owner.young[1] = RawWord(99);
    ext_owner.young[2] = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, 1, 1).0); // ExtPort
    ext_owner.young[3] = RawWord(99);
    ext_owner.young[4] = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, 0, 1).0); // ExtPid
    ext_owner.young[5] = RawWord(99);
    ext_owner.young_top = 6;
    let ext_ref = RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0);
    let ext_port = RawWord::direct(TAG_BOXED, SPACE_YOUNG, 2);
    let ext_pid = RawWord::direct(TAG_BOXED, SPACE_YOUNG, 4);
    let (local_ref, _) = ext_owner.with_heap_mut(|h| h.alloc_local_ref(1)).unwrap();
    let (local_fun, _) = ext_owner
        .with_heap_mut(|h| h.alloc_closure(0, 1, &[]))
        .unwrap();
    let local_port = RawWord::port(1, 0);
    let local_pid = RawWord::pid(1, 0);

    ext_owner
        .with_turn_read(RawWord::nil(), |read, _| {
            let chain = [
                RawWord::small(0),
                RawWord::atom(1),
                local_ref,
                ext_ref,
                local_fun,
                local_port,
                ext_port,
                local_pid,
                ext_pid,
                RawWord::EMPTY_TUPLE,
            ];
            for w in chain.windows(2) {
                assert_eq!(beam_cmp(*read, None, w[0], w[1], false), Ordering::Less);
                assert_eq!(beam_cmp(*read, None, w[1], w[0], false), Ordering::Greater);
            }
        })
        .unwrap();
}

#[test]
fn regression_deep_10000_singleton_map_keys_and_tag_overflow_in_heap_comparison() {
    const DEPTH: usize = 10_000;
    // Three DEPTH-deep 1-pair `FlatMap` chains + two 400-deep chains each consume
    // `5` words per level: `5 * (3 * DEPTH + 2 * 400)`.
    let mut owner = RegionOwner::with_capacity(DEPTH * 15 + 4_000, 64);

    let ((map_a, map_b, map_a_dup), ov) = owner
        .with_heap_mut(|heap| {
            let mut ka = RawWord::small(1);
            let mut kb = RawWord::small(2);
            let mut ka_dup = RawWord::small(1);
            for _ in 0..DEPTH {
                ka = alloc_flatmap_pairs_raw(heap, &[(ka, RawWord::small(7))]).unwrap();
                kb = alloc_flatmap_pairs_raw(heap, &[(kb, RawWord::small(7))]).unwrap();
                ka_dup = alloc_flatmap_pairs_raw(heap, &[(ka_dup, RawWord::small(7))]).unwrap();
            }
            let mut ka_400 = RawWord::small(1);
            let mut ka_dup_400 = RawWord::small(1);
            for _ in 0..400 {
                ka_400 = alloc_flatmap_pairs_raw(heap, &[(ka_400, RawWord::small(0))]).unwrap();
                ka_dup_400 =
                    alloc_flatmap_pairs_raw(heap, &[(ka_dup_400, RawWord::small(0))]).unwrap();
            }
            assert!(beam_eq_exact_in_heap(heap, None, ka_400, ka_dup_400));
            (ka, kb, ka_dup)
        })
        .unwrap();
    assert!(ov.is_none());

    owner
        .with_turn_read(RawWord::nil(), |read, _| {
            assert_eq!(
                beam_cmp_probe(*read, RawWord::small(-5), RawWord::small(3), false),
                Ordering::Less
            );
            // Positive equality at full depth must hold across independently allocated
            // structurally equal chains, not just the identity path on one shared root.
            assert!(beam_eq_exact(*read, None, map_a, map_a_dup));
            assert!(!beam_eq_exact(*read, None, map_a, map_b));
            assert_eq!(beam_cmp(*read, None, map_a, map_b, false), Ordering::Less);
            assert_eq!(beam_cmp(*read, None, map_b, map_a, true), Ordering::Greater);
        })
        .unwrap();

    // Verify `TAG_OVERFLOW` comparison inside `HeapMut` when `Young` fills mid-BIF!
    let atoms = AtomTable::with_bootstrap();
    let atom_z = atoms.intern("zzz_ov");
    let atom_a = atoms.intern("aaa_ov");
    let mut tiny_owner = RegionOwner::with_capacity(8, 32);
    let ((), ov_some) = tiny_owner
        .with_heap_mut(|heap| {
            // Allocate `b_young` (`1 + 2 = 3` words -> `young[0..3]`) and `t_young` (`3` words -> `young[3..6]`).
            let b_young = from_sign_and_limbs(heap, false, &[0x1234_5678, 0x9ABC_DEF0]);
            let t_young = heap.alloc_tuple2(b_young, RawWord::atom(atom_a));
            assert_eq!(b_young.ptr_space(), SPACE_YOUNG);
            assert_eq!(t_young.ptr_space(), SPACE_YOUNG);

            // Next `BigInt` (`3` words) overflows `Young` (`6 + 3 > 8`) into `OverflowScratch`!
            let b_ov_eq = from_sign_and_limbs(heap, false, &[0x1234_5678, 0x9ABC_DEF0]);
            let b_ov_gt = from_sign_and_limbs(heap, false, &[0x1234_5679, 0x9ABC_DEF0]);
            assert_eq!(b_ov_eq.tag(), TAG_OVERFLOW);
            assert_eq!(b_ov_gt.tag(), TAG_OVERFLOW);

            let t_ov_eq = heap.alloc_tuple2(b_ov_eq, RawWord::atom(atom_a));
            let t_ov_z = heap.alloc_tuple2(b_ov_eq, RawWord::atom(atom_z));
            assert_eq!(t_ov_eq.tag(), TAG_OVERFLOW);

            assert!(beam_eq_exact_in_heap(heap, None, b_young, b_ov_eq));
            assert!(beam_eq_arith_in_heap(heap, None, b_young, b_ov_eq));
            assert!(!beam_eq_exact_in_heap(heap, None, b_young, b_ov_gt));
            assert_eq!(
                beam_cmp_in_heap(heap, None, b_young, b_ov_gt, false),
                Ordering::Less
            );
            assert!(beam_eq_exact_in_heap(heap, None, t_young, t_ov_eq));
            assert_eq!(
                beam_cmp_in_heap(heap, Some(&atoms), t_young, t_ov_z, false),
                Ordering::Less
            );
        })
        .unwrap();
    assert!(ov_some.is_some());
}

#[test]
fn regression_adversarial_gc_limbs_bnot_zero_garbage_cross_bin_and_otp29_edges() {
    let mut owner = RegionOwner::with_capacity(512, 512);

    // 1. Verify `bigint_bnot` on a heap-resident `BigInt` allocates exactly
    //    `1 + limb_count` young words (`0` dead garbage in that young delta;
    //    scratch spills, which sit outside the delta, are separate), and verify
    //    `bigint_div` / `bigint_rem` + `bigint_add_probe`.
    owner
        .with_heap_mut(|heap| {
            assert_eq!(
                bigint_add_probe(heap, RawWord::small(10), RawWord::small(32)),
                RawWord::small(42).0
            );
            assert_eq!(
                bigint_add_probe(heap, RawWord::small(10), RawWord::atom(1)) & 0xFF,
                ERR_SENTINEL_TAG
            );
            assert_eq!(
                bigint_bnot(heap, RawWord::small(SMALL_MIN)).unwrap(),
                RawWord::small(SMALL_MAX)
            );
            assert_eq!(
                bigint_bnot(heap, RawWord::small(SMALL_MAX)).unwrap(),
                RawWord::small(SMALL_MIN)
            );

            let big_in = from_sign_and_limbs(heap, false, &[0xCAFE_BABE, 0xDEAD_BEEF]);
            let used_before = heap.young_top;
            let not_big = bigint_bnot(heap, big_in).unwrap();
            let used_after = heap.young_top;
            // Exact 3 words (`header + 2 limbs`), NOT 6 words!
            assert_eq!(used_after - used_before, 3);
            let roundtrip_big = bigint_bnot(heap, not_big).unwrap();
            assert!(beam_eq_exact_in_heap(heap, None, roundtrip_big, big_in));

            // `SMALL_MIN div -1` promotes to 1-limb `BigInt`; `SMALL_MIN rem -1 == 0` stays `Small`.
            let q_min = bigint_div(heap, RawWord::small(SMALL_MIN), RawWord::small(-1)).unwrap();
            let r_min = bigint_rem(heap, RawWord::small(SMALL_MIN), RawWord::small(-1)).unwrap();
            assert_eq!(q_min.tag(), TAG_BOXED);
            assert_eq!(to_i128_in_heap(heap, q_min), Some(-(SMALL_MIN as i128)));
            assert_eq!(r_min, RawWord::small(0));
            assert_eq!(
                bigint_div(heap, RawWord::small(1), RawWord::small(0)),
                Err(HeapErr::BadArg)
            );
            assert_eq!(
                bigint_rem(heap, RawWord::small(1), RawWord::small(0)),
                Err(HeapErr::BadArg)
            );
        })
        .unwrap();

    // 2. Adversarial raw `u64` limbs mimicking `TAG_CONS`, `TAG_BOXED`, `TAG_FORWARD`,
    //    `TAG_OVERFLOW`, and `ERR_SENTINEL_TAG` (`0x7D`) MUST NEVER be traced as pointers by GC!
    let adversarial_limbs = vec![
        (999_999usize << 5) as u64 | TAG_CONS,
        (888_888usize << 5) as u64 | TAG_BOXED,
        (777_777usize << 5) as u64 | TAG_FORWARD,
        (666_666usize << 6) as u64 | (TAG_CONS << 3) | TAG_OVERFLOW,
        (0xABu64 << 8) | ERR_SENTINEL_TAG,
    ];
    let mut gc_owner = RegionOwner::with_capacity(4, 32);
    let (adv_root, adv_ov) = gc_owner
        .with_heap_mut(|h| from_sign_and_limbs(h, true, &adversarial_limbs))
        .unwrap();
    assert_eq!(adv_root.tag(), TAG_OVERFLOW);
    let mut adv_roots = [adv_root];
    gc_owner.collect_minor(&mut adv_roots, adv_ov.as_ref());
    gc_owner.collect_minor(&mut adv_roots, None);
    assert_eq!(adv_roots[0].ptr_space(), SPACE_OLD);
    gc_owner
        .with_turn_read(adv_roots[0], |read, bw| {
            assert_eq!(read_bigint_limbs(read, bw), Some((true, adversarial_limbs)));
        })
        .unwrap();

    // 3. Cross-representation `HeapBin` vs `RefcBin` vs `SubBin` + malformed `SubBin` resilience
    //    + OTP 29 `0 / -0.0 / +0.0` map ordering, `1 << 1024 > f64::MAX`, `1 << 53`, `[1 | 2] < [1, 0]`!
    let mut cmp_owner = RegionOwner::with_capacity(1024, 512);
    let payload_100: Vec<u8> = (0u8..100).collect();
    let (
        (
            heap_bin_16,
            sub_of_refc_16,
            malformed_sub,
            m_0,
            m_neg0,
            m_pos0,
            p1024,
            neg_p1024,
            f_max,
            neg_f_max,
            p53,
            p53_plus_1,
            f_p53,
            imp_1_2,
            list_1_0,
        ),
        _,
    ) = cmp_owner
        .with_heap_mut(|h| {
            let hb = alloc_binary_raw(h, &payload_100[20..36]);
            let rb = alloc_binary_raw(h, &payload_100);
            let sb = sub_binary_slice_raw(h, rb, 20, 16).unwrap();
            // Craft an out-of-bounds `SubBin` (`byte_offset = 90, byte_len = 32 > 100`) to verify
            // graceful non-panicking comparison!
            let bad_sb = alloc_sub_bin_raw(h, 0, 0, rb, 90, 32).unwrap();

            let z_int = RawWord::small(0);
            let z_neg = h.alloc_float(-0.0);
            let z_pos = h.alloc_float(0.0);
            let m_0 = alloc_flatmap_pairs_raw(h, &[(z_int, RawWord::small(1))]).unwrap();
            let m_neg0 = alloc_flatmap_pairs_raw(h, &[(z_neg, RawWord::small(1))]).unwrap();
            let m_pos0 = alloc_flatmap_pairs_raw(h, &[(z_pos, RawWord::small(1))]).unwrap();

            let p1024 = bigint_bsl_i64(h, RawWord::small(1), 1024).unwrap();
            let neg_p1024 = bigint_neg(h, p1024).unwrap();
            let f_max = h.alloc_float(f64::MAX);
            let neg_f_max = h.alloc_float(-f64::MAX);

            let p53 = RawWord::small(1i64 << 53);
            let p53_plus_1 = RawWord::small((1i64 << 53) + 1);
            let f_p53 = h.alloc_float(9_007_199_254_740_992.0);

            let imp_1_2 = h.alloc_cons(RawWord::small(1), RawWord::small(2));
            let tail_0 = h.alloc_cons(RawWord::small(0), RawWord::nil());
            let list_1_0 = h.alloc_cons(RawWord::small(1), tail_0);

            (
                hb, sb, bad_sb, m_0, m_neg0, m_pos0, p1024, neg_p1024, f_max, neg_f_max, p53,
                p53_plus_1, f_p53, imp_1_2, list_1_0,
            )
        })
        .unwrap();

    cmp_owner
        .with_turn_read(RawWord::nil(), |read, _| {
            assert!(beam_eq_exact(*read, None, heap_bin_16, sub_of_refc_16));
            assert!(beam_eq_arith(*read, None, heap_bin_16, sub_of_refc_16));
            assert_eq!(
                beam_cmp(*read, None, heap_bin_16, sub_of_refc_16, false),
                Ordering::Equal
            );
            assert!(!beam_eq_exact(*read, None, sub_of_refc_16, malformed_sub));
            let _ = beam_cmp(*read, None, sub_of_refc_16, malformed_sub, false);

            // OTP 29: `#{0 => 1} < #{-0.0 => 1} < #{0.0 => 1}`
            assert_eq!(beam_cmp(*read, None, m_0, m_neg0, false), Ordering::Less);
            assert_eq!(beam_cmp(*read, None, m_neg0, m_pos0, false), Ordering::Less);
            assert_eq!(beam_cmp(*read, None, m_0, m_pos0, false), Ordering::Less);

            // `1 << 1024 > f64::MAX` & `-(1 << 1024) < -f64::MAX`
            assert_eq!(
                beam_cmp(*read, None, p1024, f_max, false),
                Ordering::Greater
            );
            assert_eq!(
                beam_cmp(*read, None, neg_p1024, neg_f_max, false),
                Ordering::Less
            );
            assert!(!beam_eq_arith(*read, None, p1024, f_max));

            // Exact 53-bit mantissa boundary
            assert!(beam_eq_arith(*read, None, p53, f_p53));
            assert_eq!(
                beam_cmp(*read, None, p53_plus_1, f_p53, false),
                Ordering::Greater
            );

            // Improper list `[1 | 2] < [1, 0]` (`Small(2) < Cons([0])`)
            assert_eq!(
                beam_cmp(*read, None, imp_1_2, list_1_0, false),
                Ordering::Less
            );
        })
        .unwrap();
}

#[test]
fn cross_node_pid_serial_number_node_creation_order_matches_live_otp29() {
    use dreamvm_core_heap::etf_wire::{EtfDecodeOpts, VmIdentity, decode_etf_v131_to_heap};
    use dreamvm_core_heap::term_cmp::{map_key_cmp, term_cmp_erlang, term_eq_arith, term_eq_exact};
    use dreamvm_core_word::NodeIdentityTable;
    use std::sync::Arc;

    fn encode_new_pid_ext(node: &str, id: u32, serial: u32, creation: u32) -> Vec<u8> {
        let nb = node.as_bytes();
        let mut out = Vec::with_capacity(16 + nb.len());
        out.push(131);
        out.push(88); // NEW_PID_EXT
        out.push(119); // SMALL_ATOM_UTF8_EXT
        out.push(nb.len() as u8);
        out.extend_from_slice(nb);
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&serial.to_be_bytes());
        out.extend_from_slice(&creation.to_be_bytes());
        out
    }

    fn encode_legacy_pid_ext(node: &str, id: u32, serial: u32, creation: u8) -> Vec<u8> {
        let nb = node.as_bytes();
        let mut out = Vec::with_capacity(13 + nb.len());
        out.push(131);
        out.push(103); // PID_EXT
        out.push(119); // SMALL_ATOM_UTF8_EXT
        out.push(nb.len() as u8);
        out.extend_from_slice(nb);
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&serial.to_be_bytes());
        out.push(creation);
        out
    }

    // Deliberately intern remote nodes in reverse lexicographical order (`z@x` -> `b@x` -> `a@x`)
    // AND leave `nodes` unseeded before `term_cmp_erlang` so we verify both:
    // 1. NodeSlot order (`z@x` < `b@x` < `a@x` by slot) NEVER leaks into PID term order, and
    // 2. Local PIDs (`nonode@nohost`, creation 0) interleave between `b@x` and `z@x` by
    //    `(serial, number, node_name_utf8, creation)` (`pid_common` in OTP `utils.c`).
    //
    // The case names in the tagged list below and in the Erlang `Items` list are the shared
    // comparison axes — node order (`z_5_0`/`old_b_5_0`/`a_5_0_c1`), `(serial, number)` order
    // (`a_4_0`), creation order (`a_5_0_c1` vs `a_5_0_c2`), and local interleaving (`me_*`) —
    // so keep both lists in the same order to expose drift.
    let nodes = Arc::new(NodeIdentityTable::new());
    let _ = nodes.intern("z@x", 1);
    let _ = nodes.intern("b@x", 1);
    let _ = nodes.intern("a@x", 1);

    let atoms = AtomTable::with_bootstrap();
    atoms.attach_node_table(Arc::clone(&nodes));
    let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
    let opts = EtfDecodeOpts {
        safe: false,
        used: false,
        max_bytes: 65536,
        max_containers: 1024,
        local: false,
    };

    let mut owner = RegionOwner::with_capacity(512, 64);
    let (tagged_pids, ov) = owner
        .with_heap_mut(|heap| {
            let dec = |heap: &mut dreamvm_core_heap::HeapMut<'_>, bytes: &[u8]| -> RawWord {
                decode_etf_v131_to_heap(bytes, heap, &atoms, &nodes, &local_id, None, opts)
                    .unwrap()
                    .root
            };
            let p_z_5_0 = dec(heap, &encode_new_pid_ext("z@x", 5, 0, 1));
            let p_a_5_0_c2 = dec(heap, &encode_new_pid_ext("a@x", 5, 0, 2));
            let p_a_5_0_c1 = dec(heap, &encode_new_pid_ext("a@x", 5, 0, 1));
            let p_old_b_5_0 = dec(heap, &encode_legacy_pid_ext("b@x", 5, 0, 1));
            let p_me_5_0 = RawWord::pid(5, 0);
            let p_me_5_0_c1 = dec(heap, &encode_new_pid_ext("nonode@nohost", 5, 0, 1));
            let p_a_4_0 = dec(heap, &encode_new_pid_ext("a@x", 4, 0, 1));
            let p_z_2_1 = dec(heap, &encode_new_pid_ext("z@x", 2, 1, 1));
            let p_me_3_1 = RawWord::pid(3, 1);

            vec![
                ("z_5_0", p_z_5_0),
                ("a_5_0_c2", p_a_5_0_c2),
                ("a_5_0_c1", p_a_5_0_c1),
                ("old_b_5_0", p_old_b_5_0),
                ("me_5_0", p_me_5_0),
                ("me_diff_cr", p_me_5_0_c1),
                ("a_4_0", p_a_4_0),
                ("z_2_1", p_z_2_1),
                ("me_3_1", p_me_3_1),
            ]
        })
        .unwrap();
    assert!(ov.is_none());

    let erl_sorted = run_erl(
        "MkNew = fun(Node, Id, Ser, Cr) -> \
            NB = atom_to_binary(Node, utf8), \
            binary_to_term(<<131, 88, 119, (byte_size(NB)):8, NB/binary, Id:32/big, Ser:32/big, Cr:32/big>>) \
         end, \
         MkOld = fun(Node, Id, Ser, Cr) -> \
            NB = atom_to_binary(Node, utf8), \
            binary_to_term(<<131, 103, 119, (byte_size(NB)):8, NB/binary, Id:32/big, Ser:32/big, Cr:8>>) \
         end, \
         Local = fun(Id, Ser) -> MkNew(node(), Id, Ser, erlang:system_info(creation)) end, \
         Items = [\
            {MkNew('z@x', 5, 0, 1), z_5_0},\
            {MkNew('a@x', 5, 0, 2), a_5_0_c2},\
            {MkNew('a@x', 5, 0, 1), a_5_0_c1},\
            {MkOld('b@x', 5, 0, 1), old_b_5_0},\
            {Local(5, 0), me_5_0},\
            {MkNew(node(), 5, 0, 1), me_diff_cr},\
            {MkNew('a@x', 4, 0, 1), a_4_0},\
            {MkNew('z@x', 2, 1, 1), z_2_1},\
            {Local(3, 1), me_3_1}\
         ], \
         Sorted = [Tag || {_, Tag} <- lists:sort(Items)], \
         io:format(\"~p\", [Sorted]), halt().",
    );

    // Snapshot taken after the PID decodes above (which legitimately intern node names):
    // the comparison calls below must not mint any further node, distribution entry, or
    // local-node identity.
    let pre_slots: Vec<Option<(String, u32)>> = (0..=6u32)
        .map(|slot| nodes.resolve(dreamvm_core_word::NodeSlot(slot)))
        .collect();
    assert!(pre_slots.iter().any(|s| s.is_none()), "snapshot bound");

    owner
        .with_turn_read(RawWord::nil(), |read, _| {
            let mut by_erlang = tagged_pids.clone();
            by_erlang.sort_by(|a, b| term_cmp_erlang(read, Some(&atoms), a.1, b.1));
            let mut by_map_key = tagged_pids.clone();
            by_map_key.sort_by(|a, b| map_key_cmp(read, Some(&atoms), a.1, b.1));

            let dream_names: Vec<&str> = by_erlang.iter().map(|(n, _)| *n).collect();
            let map_names: Vec<&str> = by_map_key.iter().map(|(n, _)| *n).collect();
            assert_eq!(dream_names, map_names);
            assert_eq!(format!("[{}]", dream_names.join(",")), erl_sorted);

            // Pairwise strict total-order + exact/arith anti-symmetry checks across all 9 PIDs.
            for (i, (_, pa)) in by_erlang.iter().enumerate() {
                assert!(term_eq_exact(read, None, *pa, *pa));
                assert!(term_eq_arith(read, None, *pa, *pa));
                assert_eq!(
                    term_cmp_erlang(read, Some(&atoms), *pa, *pa),
                    Ordering::Equal
                );
                for (_, pb) in &by_erlang[i + 1..] {
                    assert!(!term_eq_exact(read, None, *pa, *pb));
                    assert!(!term_eq_arith(read, None, *pa, *pb));
                    assert_eq!(
                        term_cmp_erlang(read, Some(&atoms), *pa, *pb),
                        Ordering::Less
                    );
                    assert_eq!(
                        dreamvm_core_heap::compare::beam_cmp(*read, Some(&atoms), *pa, *pb, false),
                        Ordering::Less
                    );
                    assert_eq!(
                        term_cmp_erlang(read, Some(&atoms), *pb, *pa),
                        Ordering::Greater
                    );
                }
            }
            assert!(
                nodes.local().is_none(),
                "comparing terms must not mutate NodeIdentityTable::local"
            );
            assert_eq!(
                nodes.with_dist_entries(|entries| entries.len()),
                0,
                "comparing terms must not create distribution entries"
            );
            let post_slots: Vec<Option<(String, u32)>> = (0..=6u32)
                .map(|slot| nodes.resolve(dreamvm_core_word::NodeSlot(slot)))
                .collect();
            assert_eq!(
                post_slots, pre_slots,
                "comparing terms must not intern or mutate nodes"
            );
        })
        .unwrap();
}

#[test]
fn local_fun_exact_equality_hamt_ets_etf_and_phash2_match_canonical_identity() {
    use std::sync::Arc;

    let atoms = Arc::new(AtomTable::new());
    let funs = Arc::new(FunIdentityTable::default());
    let mod_atom = atoms.intern("fun_eq_mod");
    let mod_id = 42u32;
    let lambda_idx = 1u32;
    let index = 7i32;
    let old_uniq = 123_456i32;
    funs.record(
        mod_id,
        FunIdentity {
            module_atom: mod_atom,
            uniq: [0x11; 16],
            lambdas: vec![
                FunLambda {
                    index: 0,
                    old_uniq: 111,
                    arity: 0,
                },
                FunLambda {
                    index,
                    old_uniq,
                    arity: 1,
                },
            ]
            .into(),
        },
    );
    atoms.attach_fun_table(funs);

    let mut owner = RegionOwner::with_capacity(4096, 0);
    let mut loaded_fun = RawWord::nil();
    let mut wire_fun_a = RawWord::nil();
    let mut wire_fun_diff_creator = RawWord::nil();
    let mut wire_fun_diff_uniq = RawWord::nil();
    let mut hamt_with_loaded = RawWord::nil();

    owner
        .with_heap_mut(|heap| {
            let env_a = heap.alloc_tuple(&[RawWord::small(10), RawWord::small(20)]);
            let env_b = heap.alloc_tuple(&[RawWord::small(10), RawWord::small(20)]);
            let env_c = heap.alloc_tuple(&[RawWord::small(10), RawWord::small(21)]);

            let packed_loaded = (u64::from(lambda_idx) << 32) | u64::from(mod_id);
            loaded_fun = heap.alloc_closure(CLOSURE_FLAG_HAS_MOD_ID, packed_loaded, &[env_a]);

            let alloc_wire = |heap: &mut HeapMut<'_>,
                              arity: u8,
                              old_idx: i32,
                              uniq_bytes: &[u8],
                              creator: RawWord,
                              env: RawWord| {
                let uniq_bin = alloc_binary_raw(heap, uniq_bytes);
                let packed = (u64::from(index as u32) << 32) | u64::from(mod_atom);
                let meta0 = RawWord::small((i64::from(arity) << 32) | i64::from(old_idx as u32));
                let meta1 = RawWord::small(i64::from(old_uniq));
                heap.alloc_closure(
                    CLOSURE_FLAG_WIRE_FUN,
                    packed,
                    &[meta0, meta1, uniq_bin, creator, env],
                )
            };

            let uniq1 = [0x11u8; 16];
            let uniq2 = [0x22u8; 16];
            wire_fun_a = alloc_wire(heap, 1, 0, &uniq1, RawWord::local_pid(0, 1, 1), env_b);
            wire_fun_diff_creator =
                alloc_wire(heap, 1, 9, &uniq1, RawWord::local_pid(0, 1, 99), env_a);
            wire_fun_diff_uniq = alloc_wire(heap, 1, 0, &uniq2, RawWord::local_pid(0, 1, 1), env_b);
            let wire_fun_diff_env =
                alloc_wire(heap, 1, 0, &uniq1, RawWord::local_pid(0, 1, 1), env_c);

            // 1. Two `WIRE_FUN`s differing only in `creator_pid` / `old_index` are `=:=` even without `AtomTable`.
            assert!(beam_eq_exact_in_heap(
                heap,
                None,
                wire_fun_a,
                wire_fun_diff_creator
            ));
            assert!(beam_eq_exact_in_source(
                &*heap,
                None,
                wire_fun_a,
                wire_fun_diff_creator
            ));
            assert_eq!(
                dream_map_hash64(&*heap, wire_fun_a, None),
                dream_map_hash64(&*heap, wire_fun_diff_creator, None)
            );
            assert_eq!(
                hash_term_exact(&*heap, wire_fun_a, None),
                hash_term_exact(&*heap, wire_fun_diff_creator, None)
            );

            // 2. Different `uniq` or different captured free variables are `=/=`.
            assert!(!beam_eq_exact_in_heap(
                heap,
                None,
                wire_fun_a,
                wire_fun_diff_uniq
            ));
            assert!(!beam_eq_exact_in_source(
                &*heap,
                None,
                wire_fun_a,
                wire_fun_diff_uniq
            ));
            assert!(!beam_eq_exact_in_heap(
                heap,
                None,
                wire_fun_a,
                wire_fun_diff_env
            ));

            // 3. Loaded `HAS_MOD_ID` closure and decoded `WIRE_FUN` match when `AtomTable::fun_table()` is supplied.
            assert!(beam_eq_exact_in_heap(
                heap,
                Some(&atoms),
                loaded_fun,
                wire_fun_a
            ));
            assert!(beam_eq_exact_in_source(
                &*heap,
                Some(&atoms),
                loaded_fun,
                wire_fun_a
            ));
            assert_eq!(
                dream_map_hash64(&*heap, loaded_fun, atoms.fun_table()),
                dream_map_hash64(&*heap, wire_fun_a, atoms.fun_table())
            );
            assert_eq!(
                hash_term_exact(&*heap, loaded_fun, atoms.fun_table()),
                hash_term_exact(&*heap, wire_fun_a, atoms.fun_table())
            );

            // 4. HAMT lookup, update, & remove with `AtomTable`: `HAS_MOD_ID` <-> `WIRE_FUN`.
            let empty_hamt = alloc_empty_hamt_raw(heap);
            let h1 =
                hamt_insert_raw(heap, None, empty_hamt, wire_fun_a, RawWord::small(777)).unwrap();
            assert_eq!(
                hamt_get_in_heap(heap, None, h1, wire_fun_diff_creator),
                Ok(RawWord::small(777))
            );
            assert_eq!(
                hamt_get_in_heap(heap, None, h1, wire_fun_diff_uniq),
                Err(HeapErr::BadKey)
            );

            // Populate >32 keys so HAMT stays above `MAX_FLATMAP_ARITY` across `remove`.
            let mut h_loaded = empty_hamt;
            for k in 0..34i64 {
                h_loaded = hamt_insert_raw(
                    heap,
                    Some(&atoms),
                    h_loaded,
                    RawWord::small(k),
                    RawWord::small(k),
                )
                .unwrap();
            }
            h_loaded = hamt_insert_raw(
                heap,
                Some(&atoms),
                h_loaded,
                loaded_fun,
                RawWord::small(888),
            )
            .unwrap();
            assert_eq!(
                hamt_get_in_heap(heap, Some(&atoms), h_loaded, wire_fun_a),
                Ok(RawWord::small(888))
            );
            // Overwrite via `WIRE_FUN`, then read back via `HAS_MOD_ID`.
            let h_overwritten = hamt_insert_raw(
                heap,
                Some(&atoms),
                h_loaded,
                wire_fun_diff_creator,
                RawWord::small(999),
            )
            .unwrap();
            assert_eq!(
                hamt_get_in_heap(heap, Some(&atoms), h_overwritten, loaded_fun),
                Ok(RawWord::small(999))
            );
            // Remove via `WIRE_FUN`, verify `HAS_MOD_ID` is absent.
            let h_removed = hamt_remove_raw(heap, Some(&atoms), h_overwritten, wire_fun_a)
                .unwrap()
                .expect("key must exist for removal");
            assert_eq!(
                hamt_get_in_heap(heap, Some(&atoms), h_removed, loaded_fun),
                Err(HeapErr::BadKey)
            );

            // Retain `h_loaded` to verify `TurnRead` `map_get_general`.
            hamt_with_loaded = h_loaded;

            // 5. ETS Set / Bag / OrderedSet find `wire_fun_a` when inserted as `loaded_fun`!
            for table_type in [
                EtsTableType::Set,
                EtsTableType::Bag,
                EtsTableType::OrderedSet,
            ] {
                let tab = EtsTable::with_atoms(table_type, 1, Arc::clone(&atoms)).unwrap();
                let row_loaded = heap.alloc_tuple(&[loaded_fun, RawWord::small(42)]);
                tab.insert_in_heap(heap, row_loaded).unwrap();
                assert!(
                    tab.member_in_heap(heap, wire_fun_a),
                    "ETS {table_type:?} must match wire_fun against loaded fun"
                );
                assert!(
                    tab.member_in_heap(heap, wire_fun_diff_creator),
                    "ETS {table_type:?} must match wire_fun with different creator"
                );
                let elem = tab.lookup_element_in_heap(heap, wire_fun_a, 2).unwrap();
                if table_type == EtsTableType::Bag {
                    assert_eq!(elem.tag(), TAG_CONS);
                    assert_eq!(heap.young[elem.ptr_index()], RawWord::small(42));
                    assert_eq!(heap.young[elem.ptr_index() + 1], RawWord::nil());
                } else {
                    assert_eq!(elem, RawWord::small(42));
                }
                assert!(tab.delete_key_in_heap(heap, wire_fun_a));
                assert!(!tab.member_in_heap(heap, loaded_fun));
            }
        })
        .unwrap();

    // 6. `TurnRead` `beam_eq_exact`, `beam_eq_exact`, and `phash2`.
    owner
        .with_turn_read(RawWord::nil(), |read, _| {
            assert!(beam_eq_exact(
                *read,
                None,
                wire_fun_a,
                wire_fun_diff_creator
            ));
            assert!(!beam_eq_exact(*read, None, wire_fun_a, wire_fun_diff_uniq));
            assert!(beam_eq_exact(*read, Some(&atoms), loaded_fun, wire_fun_a));
            assert_eq!(
                map_get_general(read, Some(&atoms), hamt_with_loaded, wire_fun_a, None),
                Ok(Some(RawWord::small(888)))
            );
            let h_loaded = phash2_turn_read(read, &atoms, loaded_fun).unwrap();
            let h_wire = phash2_turn_read(read, &atoms, wire_fun_a).unwrap();
            let h_wire_diff = phash2_turn_read(read, &atoms, wire_fun_diff_creator).unwrap();
            assert_eq!(h_loaded, h_wire);
            assert_eq!(h_wire, h_wire_diff);
        })
        .unwrap();
}
