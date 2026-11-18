use core::cmp::Ordering;
use std::path::Path;
use std::process::Command;

use dreamvm_core_heap::bigint::{
    bigint_abs, bigint_add, bigint_band, bigint_bnot, bigint_bor, bigint_bsl, bigint_bsl_i64,
    bigint_bsr, bigint_bsr_i64, bigint_bxor, bigint_div_rem, bigint_mul, bigint_neg, bigint_sub,
    bigint_to_f64, bigint_to_f64_in_heap, from_i64, from_i128, from_sign_and_limbs, from_u64,
    from_u128, read_bigint_limbs, read_bigint_view, to_i64_in_heap, to_i128_in_heap,
};
use dreamvm_core_heap::binary::{alloc_binary_raw, sub_bitstring_slice_raw};
use dreamvm_core_heap::compare::{
    beam_cmp, beam_cmp_with_atom_table, beam_eq_arith, beam_eq_exact, beam_eq_exact_probe,
};
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::hamt::map_put_raw;
use dreamvm_core_heap::{HeapErr, HeapMut, RegionOwner};
use dreamvm_core_word::{
    AtomTable, HDR_BIG_INT, HDR_SUBTAG_MASK, RawWord, SMALL_MAX, SMALL_MIN, SPACE_OLD, SPACE_YOUNG,
    TAG_BOXED, TAG_OVERFLOW, TAG_SMALL,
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

fn assert_canonical_int(owner: &RegionOwner, w: RawWord, expected_i128: Option<i128>) {
    if let Some(v) = expected_i128
        && v >= SMALL_MIN as i128
        && v <= SMALL_MAX as i128
    {
        assert_eq!(w.tag(), TAG_SMALL, "expected Small for {v}, got {w:?}");
        assert_eq!(w.as_small(), Some(v as i64));
        return;
    }
    if let Some(s) = w.as_small() {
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
                    assert!(mag > (1u64 << 60), "non-canonical neg BigInt {mag}");
                } else {
                    assert!(mag > SMALL_MAX as u64, "non-canonical pos BigInt {mag}");
                }
            }
        })
        .unwrap();
}

fn run_erl(eval: &str) -> String {
    if let Ok(out) = Command::new("erl")
        .args(["-noshell", "-eval", eval])
        .output()
        && out.status.success()
    {
        return String::from_utf8_lossy(&out.stdout).trim().to_string();
    }
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = Command::new("mise")
        .current_dir(repo_root)
        .args(["exec", "--", "erl", "-noshell", "-eval", eval])
        .output()
        .expect("failed to invoke mise exec -- erl");
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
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
            let canonical_small_min = from_sign_and_limbs(heap, true, &[1u64 << 60, 0]);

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
        assert_canonical_int(&owner, w, Some(expected));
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
        // Focus half the cases near `i61`/`i64`/`i128` boundaries and half across full `i128`.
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

        assert_canonical_int(&owner, ra, Some(a));
        assert_canonical_int(&owner, rb, Some(b));
        if let Some(s) = a.checked_add(b) {
            assert_canonical_int(&owner, sum, Some(s));
        }
        if let Some(d) = a.checked_sub(b) {
            assert_canonical_int(&owner, diff, Some(d));
        }
        if let Some(p) = a.checked_mul(b) {
            assert_canonical_int(&owner, prod, Some(p));
        }
        assert_canonical_int(&owner, neg_a, a.checked_neg());
        assert_canonical_int(&owner, abs_a, a.checked_abs());

        if let Some((rq, rr)) = div_res {
            assert_canonical_int(&owner, rq, a.checked_div(b));
            assert_canonical_int(&owner, rr, a.checked_rem(b));

            // Algebraic division identity even for > 128-bit values:
            // `q * b + r == a`, `|r| < |b|`, and `r` matches sign of `a` (or 0).
            let ((recon, abs_r, abs_b), _) = owner
                .with_heap_mut(|heap| {
                    let qb = bigint_mul(heap, rq, rb).unwrap();
                    let recon = bigint_add(heap, qb, rr).unwrap();
                    let abs_r = bigint_abs(heap, rr).unwrap();
                    let abs_b = bigint_abs(heap, rb).unwrap();
                    (recon, abs_r, abs_b)
                })
                .unwrap();
            owner
                .with_turn_read(recon, |read, _| {
                    assert!(beam_eq_exact(*read, recon, ra));
                    assert_eq!(beam_cmp(*read, abs_r, abs_b, false), Ordering::Less);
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
        _,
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

    owner
        .with_turn_read(RawWord::nil(), |read, _| {
            assert_eq!(beam_cmp(*read, p58, f_p58, false), Ordering::Equal);
            assert!(beam_eq_arith(*read, p58, f_p58));
            assert!(!beam_eq_exact(*read, p58, f_p58));
            assert_eq!(beam_cmp(*read, p58, f_p58, true), Ordering::Less);

            // `(1 << 58) + 1 > float(1 << 58)`!
            assert_eq!(beam_cmp(*read, p58_plus_1, f_p58, false), Ordering::Greater);
            assert!(!beam_eq_arith(*read, p58_plus_1, f_p58));

            // 100-bit `BigInt` vs `2.0^100`
            assert_eq!(beam_cmp(*read, p100, f_p100, false), Ordering::Equal);
            assert!(beam_eq_arith(*read, p100, f_p100));
            assert_eq!(
                beam_cmp(*read, p100_plus_1, f_p100, false),
                Ordering::Greater
            );
            assert_eq!(beam_cmp(*read, p100_minus_1, f_p100, false), Ordering::Less);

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
    let mut owner = RegionOwner::with_capacity(DEPTH * 11, 128);

    let ((list_a, list_b, tup_a, tup_b), ov) = owner
        .with_heap_mut(|heap| {
            // Deeply nested lists `[[[[1]]]]` vs `[[[[2]]]]` (depth 10,000!)
            let mut la = RawWord::small(1);
            let mut lb = RawWord::small(2);
            for _ in 0..DEPTH {
                la = heap.alloc_cons(la, RawWord::nil());
                lb = heap.alloc_cons(lb, RawWord::nil());
            }

            // Deeply nested 10,000-element tuple chain `{0, {1, ...}}`
            let mut ta = RawWord::small(100);
            let mut tb = RawWord::small(200);
            for i in (0..DEPTH).rev() {
                let k = RawWord::small(i as i64);
                ta = heap.alloc_tuple2(k, ta);
                tb = heap.alloc_tuple2(k, tb);
            }
            (la, lb, ta, tb)
        })
        .unwrap();
    assert!(ov.is_none());

    owner
        .with_turn_read(RawWord::nil(), |read, _| {
            assert!(beam_eq_exact(*read, list_a, list_a));
            assert!(!beam_eq_exact(*read, list_a, list_b));
            assert_eq!(beam_cmp(*read, list_a, list_b, false), Ordering::Less);
            assert_eq!(beam_cmp(*read, list_b, list_a, true), Ordering::Greater);

            assert!(beam_eq_exact(*read, tup_a, tup_a));
            assert!(!beam_eq_exact(*read, tup_a, tup_b));
            assert_eq!(beam_cmp(*read, tup_a, tup_b, false), Ordering::Less);
            assert_eq!(beam_cmp(*read, tup_b, tup_a, true), Ordering::Greater);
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
                hamt_a =
                    map_put_raw(heap, hamt_a, RawWord::small(k), RawWord::small(k * 2)).unwrap();
            }
            let hamt_b =
                map_put_raw(heap, hamt_a, RawWord::small(36), RawWord::small(999)).unwrap();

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
            assert!(beam_eq_arith(*read, pos_zero, neg_zero));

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
                assert_eq!(beam_cmp(*read, w[0], w[1], false), Ordering::Less);
                assert_eq!(beam_cmp(*read, w[1], w[0], false), Ordering::Greater);
            }

            // Atom UTF-8 ordering vs index ordering
            assert_eq!(
                beam_cmp_with_atom_table(
                    *read,
                    Some(&atoms),
                    RawWord::atom(atom_alpha),
                    RawWord::atom(atom_zebra),
                    false
                ),
                Ordering::Less
            );

            // Tuple arity first: `{}` < `{1}`
            assert_eq!(beam_cmp(*read, tup0, tup1, false), Ordering::Less);

            // Improper list `[1 | alpha] < [1]` (`Atom < Nil`)
            assert_eq!(
                beam_cmp(*read, improper_cons, cons_w, false),
                Ordering::Less
            );

            // Maps: keys use exact order even under `<` / `==`; values follow `exact` flag!
            assert_eq!(
                beam_cmp(*read, map_int_key, map_float_key, false),
                Ordering::Less
            );
            assert_eq!(
                beam_cmp(*read, map_neg_zero_key, map_pos_zero_key, false),
                Ordering::Less
            );
            assert!(!beam_eq_arith(*read, map_int_key, map_float_key));
            assert!(!beam_eq_arith(*read, map_neg_zero_key, map_pos_zero_key));
            assert!(beam_eq_arith(*read, map_int_val, map_float_val));
            assert!(!beam_eq_exact(*read, map_int_val, map_float_val));
            assert_eq!(
                beam_cmp(*read, map_int_val, map_float_val, false),
                Ordering::Equal
            );
            assert_eq!(
                beam_cmp(*read, map_int_val, map_float_val, true),
                Ordering::Less
            );
            assert_eq!(beam_cmp(*read, hamt_a, hamt_b, false), Ordering::Less);

            // Bitstrings: `<<1:3>> > <<1:4>>`, `<<1:3>> > <<0:4>>`, `<<1:3>> < <<2:4>>`
            assert_eq!(beam_cmp(*read, bs_1_3, bs_1_4, false), Ordering::Greater);
            assert_eq!(beam_cmp(*read, bs_1_3, bs_0_4, false), Ordering::Greater);
            assert_eq!(beam_cmp(*read, bs_1_3, bs_2_4, false), Ordering::Less);

            // Live differential oracle against pinned OTP 29 `erl`!
            let erl_out = run_erl(
                "io:format(\"~p,~p,~p,~p,~p,~p,~p,~p,~p,~p,~p,~p\", [\
                 0.0 =:= -0.0, \
                 0.0 == -0.0, \
                 (1 bsl 58) + 1 == float(1 bsl 58), \
                 (1 bsl 58) + 1 > float(1 bsl 58), \
                 -17 band 30, \
                 (-1 bsl 70) bsr 10, \
                 #{1 => a} < #{1.0 => a}, \
                 #{1 => 1} == #{1 => 1.0}, \
                 #{1 => 1} =:= #{1 => 1.0}, \
                 <<1:3>> < <<1:4>>, \
                 <<1:3>> < <<2:4>>, \
                 [1 | alpha] < [1]\
                 ]), halt().",
            );
            let mut dream_fields = Vec::new();
            dream_fields.push(beam_eq_exact(*read, pos_zero, neg_zero).to_string());
            dream_fields.push(beam_eq_arith(*read, pos_zero, neg_zero).to_string());
            let mut f58_owner = RegionOwner::with_capacity(8, 8);
            let (f58_word, _) = f58_owner
                .with_heap_mut(|h| h.alloc_float((1u64 << 58) as f64))
                .unwrap();
            f58_owner
                .with_turn_read(RawWord::nil(), |tr, _| {
                    dream_fields.push(
                        beam_eq_arith(*tr, RawWord::small((1i64 << 58) + 1), f58_word).to_string(),
                    );
                    dream_fields.push(
                        (beam_cmp(*tr, RawWord::small((1i64 << 58) + 1), f58_word, false)
                            == Ordering::Greater)
                            .to_string(),
                    );
                })
                .unwrap();
            let mut op_owner = RegionOwner::with_capacity(32, 32);
            let ((band_res, bsr_res), _) = op_owner
                .with_heap_mut(|h| {
                    let b = bigint_band(h, RawWord::small(-17), RawWord::small(30)).unwrap();
                    let s1 = bigint_bsl_i64(h, RawWord::small(-1), 70).unwrap();
                    let s2 = bigint_bsr_i64(h, s1, 10).unwrap();
                    (b, s2)
                })
                .unwrap();
            dream_fields.push(band_res.as_small().unwrap().to_string());
            dream_fields.push(bsr_res.as_small().unwrap().to_string());
            dream_fields.push(
                (beam_cmp(*read, map_int_key, map_float_key, false) == Ordering::Less).to_string(),
            );
            dream_fields.push(beam_eq_arith(*read, map_int_val, map_float_val).to_string());
            dream_fields.push(beam_eq_exact(*read, map_int_val, map_float_val).to_string());
            dream_fields
                .push((beam_cmp(*read, bs_1_3, bs_1_4, false) == Ordering::Less).to_string());
            dream_fields
                .push((beam_cmp(*read, bs_1_3, bs_2_4, false) == Ordering::Less).to_string());
            dream_fields.push(
                (beam_cmp_with_atom_table(*read, Some(&atoms), improper_cons, cons_w, false)
                    == Ordering::Less)
                    .to_string(),
            );

            assert_eq!(dream_fields.join(","), erl_out);
        })
        .unwrap();
}
