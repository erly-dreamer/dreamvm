#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use core::cmp::Ordering;
use core::mem::size_of;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrd};
use std::sync::{Arc, Mutex};

use dreamvm_core_bif::nif_rustler_bridge::is_immediate_word;
use dreamvm_core_bif::registry::{CORE_BIF_TABLE, CoreBifEnv, CoreBifFn};
use dreamvm_core_bif::term_ops::{AlignedBytes, build_map_from_unique_pairs};
use dreamvm_core_bif::yielding::{
    BifColdOutcome, CoreYieldStep, CoreYieldingBif, ExcClass, decline_call, raise_cold_raw,
    raise_nif_error_raw, take_pending_cold_outcome, trap_to, yield_core_bif,
};
use dreamvm_core_bif::{
    BIF_RAW, BifCtx, BifErr, BifRet, BifVal, RegionOwnerBifExt, bif_hd, bif_tl, bif_ws_mask_xor4,
};
use dreamvm_core_heap::binary::{
    ON_HEAP_BIN_LIMIT, alloc_binary_raw, alloc_sub_bin_raw, bitstring_referenced_byte_size_raw,
    sub_bitstring_slice_raw,
};
use dreamvm_core_heap::bs_match::{
    bs_get_u16_be_raw, bs_start_match_raw, extract_aligned_bytes_in_heap,
};
use dreamvm_core_heap::cold_resources::{
    ColdResourceTable, MagicRefPayload, SharedColdResourceTable, alloc_cold_handle_in_heap,
};
use dreamvm_core_heap::compare::{
    beam_cmp, beam_cmp_in_heap, beam_eq_arith, beam_eq_arith_in_heap, beam_eq_exact,
    beam_eq_exact_in_heap,
};
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::flatmap::flatmap_or_hamt_get_in_heap;
use dreamvm_core_heap::portable_hash::make_hash2_turn_read;
use dreamvm_core_heap::{
    AllocCategory, Binary, HeapMut, OriginAlloc, ProcWordVec, Processes, RegionOwner,
};
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_OK, ATOM_TRUE, AtomTable, CLOSURE_FLAG_EXT_FUN, RawWord, SMALL_MAX, SMALL_MIN,
    TAG_BOXED, TAG_CONS, TAG_OVERFLOW, TAG_SMALL, TAG_TUPLE,
};

static ORIGIN_LOCK: Mutex<()> = Mutex::new(());

fn run_erl(eval: &str) -> String {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let out = Command::new(erl)
        .current_dir(repo_root)
        .args([
            "-noshell",
            "-eval",
            eval,
            "-s",
            "init",
            "stop",
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("failed to invoke erl");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "erl exited with {:?}: stdout={} stderr={stderr}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
    );
    String::from_utf8(out.stdout)
        .unwrap_or_else(|err| {
            panic!(
                "erl stdout was not UTF-8: {err}\nstdout bytes: {:?}\nstderr: {stderr}",
                err.as_bytes(),
            )
        })
        .trim()
        .to_string()
}

fn alloc_bitstring(heap: &mut HeapMut<'_>, bytes: &[u8], total_bits: usize) -> RawWord {
    let needed_bytes = total_bits.div_ceil(8);
    let slice = &bytes[..needed_bytes];
    let rem_bits = (total_bits & 7) as u8;
    if rem_bits == 0 {
        return alloc_binary_raw(heap, slice);
    }
    let tail_mask = 0xFFu8 << (8 - rem_bits);
    let root_raw = if slice.last().is_some_and(|&b| (b & !tail_mask) != 0) {
        if needed_bytes <= ON_HEAP_BIN_LIMIT {
            let mut stack_buf = [0u8; ON_HEAP_BIN_LIMIT];
            let dst = &mut stack_buf[..needed_bytes];
            dst.copy_from_slice(slice);
            if let Some(last) = dst.last_mut() {
                *last &= tail_mask;
            }
            alloc_binary_raw(heap, dst)
        } else {
            let mut masked = slice.to_vec();
            if let Some(last) = masked.last_mut() {
                *last &= tail_mask;
            }
            alloc_binary_raw(heap, &masked)
        }
    } else {
        alloc_binary_raw(heap, slice)
    };
    alloc_sub_bin_raw(heap, rem_bits, 0, root_raw, 0, total_bits >> 3).unwrap()
}

fn alloc_external_fun(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    module: &str,
    function: &str,
    arity: u8,
) -> RawWord {
    let m = RawWord::atom(atoms.intern(module));
    let f = RawWord::atom(atoms.intern(function));
    let a = RawWord::small(i64::from(arity));
    heap.alloc_closure(CLOSURE_FLAG_EXT_FUN, u64::from(arity), &[m, f, a])
}

#[test]
fn abi_sizes_cold_sentinel_and_zero_alloc_fast_paths() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(size_of::<BifRet<'static>>(), 8);
    assert_eq!(BifRet::<'static>::COLD_ERR_CODE, 7);

    // `TAG_OVERFLOW` (`0b111`) is NOT immediate.
    assert!(is_immediate_word(RawWord::small(0)));
    assert!(is_immediate_word(RawWord::atom(ATOM_OK)));
    assert!(is_immediate_word(RawWord::nil()));
    assert!(!is_immediate_word(RawWord::overflow_ref(TAG_BOXED, 0)));
    assert!(!is_immediate_word(RawWord::overflow_ref(TAG_CONS, 2)));
    assert!(!is_immediate_word(RawWord::overflow_ref(TAG_TUPLE, 4)));

    let cold_ret = BifRet::<'static>::cold_outcome(dreamvm_core_bif::BIF_RAW);
    assert!(cold_ret.is_err());
    assert!(cold_ret.is_cold_outcome());
    assert_eq!(cold_ret.err_code(), Some(BifRet::<'static>::COLD_ERR_CODE));

    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(64, 64);
    let (ret, ov) = owner
        .with_bif_ctx(|ctx| {
            let tup = ctx.tuple(&[
                BifVal::atom(BIF_RAW, ATOM_OK),
                BifVal::small(BIF_RAW, 100),
                BifVal::small(BIF_RAW, 200),
            ]);
            tup.raw(dreamvm_core_bif::BIF_RAW)
        })
        .unwrap();
    assert!(ov.is_none());

    owner
        .with_bif_ctx(|ctx| {
            let env = CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 1, 1), &atoms, &ets);
            assert_eq!(env.tuple_len(ret), Some(3));
            assert_eq!(env.tuple_element(ret, 0), Some(RawWord::atom(ATOM_OK)));
            assert_eq!(
                env.tuple_element(ret, 1).and_then(|w| env.as_i64(w)),
                Some(100)
            );
            assert_eq!(
                env.tuple_element(ret, 2).and_then(|w| env.as_i64(w)),
                Some(200)
            );
            assert!(take_pending_cold_outcome().is_none());
        })
        .unwrap();
}

#[test]
fn cold_outcome_variants_exception_yield_trap_and_decline() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(128, 128);

    owner
        .with_bif_ctx(|ctx| {
            let env = CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 1, 1), &atoms, &ets);

            let ret_exc = raise_cold_raw(ExcClass::Throw, RawWord::atom(ATOM_OK));
            assert!(ret_exc.is_cold_outcome());
            assert!(matches!(
                take_pending_cold_outcome().as_deref(),
                Some(BifColdOutcome::Exception {
                    class: ExcClass::Throw,
                    reason_raw,
                    is_nif_error: false,
                }) if *reason_raw == RawWord::atom(ATOM_OK)
            ));

            let err_reason = env.intern_atom("custom_nif_err").unwrap();
            let ret_nif = raise_nif_error_raw(err_reason);
            assert!(ret_nif.is_cold_outcome());
            assert!(matches!(
                take_pending_cold_outcome().as_deref(),
                Some(BifColdOutcome::Exception {
                    class: ExcClass::Error,
                    reason_raw,
                    is_nif_error: true,
                }) if *reason_raw == err_reason
            ));

            let ret_trap = trap_to("re", "grun", &[RawWord::small(1), RawWord::nil()]);
            assert!(ret_trap.is_cold_outcome());
            assert!(matches!(
                take_pending_cold_outcome().as_deref(),
                Some(BifColdOutcome::Trap {
                    module: "re",
                    function: "grun",
                    args,
                }) if args.as_slice() == [RawWord::small(1), RawWord::nil()]
            ));

            let ret_decline = decline_call();
            assert!(ret_decline.is_cold_outcome());
            assert!(matches!(
                take_pending_cold_outcome().as_deref(),
                Some(BifColdOutcome::NotHandled)
            ));
        })
        .unwrap();

    struct SumYield {
        remaining: i64,
        acc: i64,
    }
    impl CoreYieldingBif for SumYield {
        fn step(
            &mut self,
            _ctx: &mut BifCtx<'_>,
            _atoms: &AtomTable,
            _resources: &mut ColdResourceTable,
            _roots: &mut ProcWordVec,
            budget: u32,
        ) -> CoreYieldStep {
            let mut steps = 0u32;
            while self.remaining > 0 && steps < budget {
                self.acc += self.remaining;
                self.remaining -= 1;
                steps += 1;
            }
            if self.remaining == 0 {
                CoreYieldStep::Complete {
                    result: RawWord::small(self.acc),
                    reductions: steps,
                }
            } else {
                CoreYieldStep::Yielded { reductions: steps }
            }
        }
    }

    owner
        .with_bif_ctx(|ctx| {
            fn bif_yield<'call>(
                env: &mut CoreBifEnv<'_, 'call, '_>,
                _args: &[BifVal<'call>],
            ) -> BifRet<'call> {
                env.ctx.charge_work(5);
                yield_core_bif(
                    Box::new(SumYield {
                        remaining: 10,
                        acc: 0,
                    }),
                    ProcWordVec::new_in(OriginAlloc::new()),
                )
            }
            let _fp: CoreBifFn = bif_yield;
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 1, 1), &atoms, &ets);
            let ret = bif_yield(&mut env, &[]);
            assert_eq!(ret, BifRet::cold_outcome(BIF_RAW));
            assert_eq!(env.ctx.extra_reds, 5);
            let Some(BifColdOutcome::Yield {
                work: mut cont,
                mut roots,
            }) = take_pending_cold_outcome().map(|b| *b)
            else {
                panic!("expected Yield");
            };
            let mut res_tbl = ColdResourceTable::new();
            assert!(matches!(
                cont.step(ctx, &atoms, &mut res_tbl, &mut roots, 4),
                CoreYieldStep::Yielded { reductions: 4 }
            ));
            assert!(matches!(
                cont.step(ctx, &atoms, &mut res_tbl, &mut roots, 10),
                CoreYieldStep::Complete { result, reductions: 6 } if result == RawWord::small(55)
            ));
        })
        .unwrap();
}

#[test]
fn term_ops_full_surface_and_builders() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let resources = SharedColdResourceTable::new();
    let mut owner = RegionOwner::with_capacity(256, 64);

    #[derive(Debug, PartialEq)]
    struct MyRes(u64);

    let (raw_words, ov) = owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            env.meta.resources = &resources;

            let t_nil = RawWord::nil();
            let t_true = RawWord::atom(ATOM_TRUE);
            let t_false = RawWord::atom(ATOM_FALSE);
            let t_atom = env.intern_atom("custom_v2_atom").unwrap();
            let t_small = env.alloc_i64(-12345);
            let t_big_u64 = env.alloc_u64((SMALL_MAX as u64) + 100);
            let t_big_neg = env.alloc_bigint_from_limbs(true, &[1, 2]).unwrap();
            let t_f64 = env.alloc_f64(3.25).unwrap();
            let t_pid = RawWord::pid(42, 1);
            let t_port = RawWord::port(7, 0);
            let t_ref = env.ctx.heap.alloc_local_ref(999);
            let t_small_bin = env.alloc_bytes(b"hello!").unwrap();
            let t_refc_bin = env.alloc_bytes(&[0xAB; 128]).unwrap();
            let t_bits = alloc_bitstring(&mut env.ctx.heap, &[0b1010_0000], 3);
            let t_unaligned_whole =
                sub_bitstring_slice_raw(&mut env.ctx.heap, t_small_bin, 4, 16).unwrap();
            let t_charlist = env.alloc_charlist("λA").unwrap();
            let t_ext_fun = alloc_external_fun(&mut env.ctx.heap, &atoms, "lists", "reverse", 1);
            let t_res = env.alloc_resource(MyRes(777));
            let magic_cold = env.meta.resources.alloc_magic_ref(MagicRefPayload::Custom {
                kind_tag: 9,
                data: Arc::new("magic_val".to_owned()),
            });
            let t_magic = alloc_cold_handle_in_heap(&mut env.ctx.heap, &magic_cold);
            let t_tuple = env.alloc_tuple(&[t_true, t_small, t_big_u64]).unwrap();
            let t_improper = env.alloc_improper_list(&[t_small, t_true], t_atom).unwrap();

            assert!(env.alloc_f64(f64::NAN).is_err());
            assert!(env.alloc_f64(f64::INFINITY).is_err());
            assert_eq!(env.intern_atom(&"x".repeat(256)), Err(BifErr::SystemLimit));

            vec![
                t_nil,             // 0
                t_true,            // 1
                t_false,           // 2
                t_atom,            // 3
                t_small,           // 4
                t_big_u64,         // 5
                t_big_neg,         // 6
                t_f64,             // 7
                t_pid,             // 8
                t_port,            // 9
                t_ref,             // 10
                t_small_bin,       // 11
                t_refc_bin,        // 12
                t_bits,            // 13
                t_unaligned_whole, // 14
                t_charlist,        // 15
                t_ext_fun,         // 16
                t_res,             // 17
                t_magic,           // 18
                t_tuple,           // 19
                t_improper,        // 20
            ]
        })
        .unwrap();
    assert!(ov.is_none());

    owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 1, 5), &atoms, &ets);
            env.meta.resources = &resources;

            assert!(raw_words[0].is_nil());
            assert_eq!(
                env.try_fold_list(raw_words[0], 0i64, |a, _| Ok::<_, ()>(a + 1)),
                Ok(Some(0))
            );
            assert_eq!(raw_words[1].as_atom(), Some(ATOM_TRUE));
            assert_eq!(raw_words[2].as_atom(), Some(ATOM_FALSE));
            assert!(env.is_atom_str(raw_words[3], "custom_v2_atom"));
            assert!(!env.is_atom_str(raw_words[3], "other"));
            assert_eq!(
                env.atom_str(raw_words[3]).as_deref(),
                Some("custom_v2_atom")
            );

            assert!(env.is_integer(raw_words[4]));
            assert_eq!(env.as_i64(raw_words[4]), Some(-12345));
            assert_eq!(env.as_isize(raw_words[4]), Some(-12345));
            assert_eq!(env.as_u64(raw_words[4]), None);

            assert!(env.is_integer(raw_words[5]));
            assert_eq!(env.as_u64(raw_words[5]), Some((SMALL_MAX as u64) + 100));
            assert_eq!(
                env.as_integer_sign_magnitude(raw_words[5]),
                Some((false, vec![(SMALL_MAX as u64) + 100]))
            );
            assert_eq!(
                env.as_number_f64(raw_words[5]),
                Some(((SMALL_MAX as u64) + 100) as f64)
            );

            assert!(env.is_integer(raw_words[6]));
            assert_eq!(env.as_i64(raw_words[6]), None);
            assert_eq!(
                env.as_integer_sign_magnitude(raw_words[6]),
                Some((true, vec![1, 2]))
            );

            assert!(!env.is_integer(raw_words[7]));
            assert_eq!(env.as_f64(raw_words[7]), Some(3.25));
            assert!(env.is_pid(raw_words[8]));
            assert!(env.is_port(raw_words[9]));
            assert!(env.local_ref_id(raw_words[10]).is_some());

            assert!(env.is_binary(raw_words[11]));
            assert_eq!(env.bit_size(raw_words[11]), Some(48));
            assert_eq!(
                bitstring_referenced_byte_size_raw(&env.ctx.heap, raw_words[11]),
                Ok(6)
            );
            assert_eq!(
                env.as_aligned_bytes(raw_words[11]).unwrap().as_slice(),
                b"hello!"
            );

            assert!(env.is_binary(raw_words[12]));
            assert_eq!(env.bit_size(raw_words[12]), Some(128 * 8));
            let aligned = env.as_aligned_bytes(raw_words[12]).unwrap();
            assert!(matches!(aligned, AlignedBytes::Shared { .. }));
            assert_eq!(aligned.len(), 128);

            assert!(!env.is_binary(raw_words[13]));
            assert_eq!(env.bit_size(raw_words[13]), Some(3));
            assert_eq!(
                bitstring_referenced_byte_size_raw(&env.ctx.heap, raw_words[13]),
                Ok(0)
            );
            assert!(env.as_aligned_bytes(raw_words[13]).is_none());
            assert!(env.copy_aligned_bitstring_bytes(raw_words[13]).is_none());

            assert!(env.is_binary(raw_words[14]));
            assert_eq!(env.bit_size(raw_words[14]), Some(16));
            assert_eq!(
                bitstring_referenced_byte_size_raw(&env.ctx.heap, raw_words[14]),
                Ok(2)
            );
            assert_eq!(
                env.copy_aligned_bitstring_bytes(raw_words[14]).unwrap(),
                vec![0x86, 0x56]
            );
            assert_eq!(
                env.as_aligned_bytes(raw_words[14]).unwrap().as_slice(),
                [0x86, 0x56]
            );

            let chars = env
                .try_fold_list(raw_words[15], Vec::new(), |mut v, elem| {
                    v.push(env.as_i64(elem).unwrap());
                    Ok::<_, ()>(v)
                })
                .unwrap()
                .unwrap();
            assert_eq!(chars, vec!['λ' as i64, 'A' as i64]);

            assert_eq!(raw_words[16].tag(), TAG_BOXED);
            assert_eq!(
                env.with_resource::<MyRes, _>(raw_words[17], |r| r.0),
                Some(777)
            );
            assert_eq!(env.get_resource_arc::<MyRes>(raw_words[17]).unwrap().0, 777);

            let magic_id = env.read_cold_id(raw_words[18]).unwrap();
            assert_eq!(
                env.meta.resources.with_magic_ref(
                    magic_id.slot_idx,
                    magic_id.generation,
                    |payload| matches!(payload, MagicRefPayload::Custom { kind_tag: 9, .. })
                ),
                Some(true)
            );

            assert_eq!(env.tuple_len(raw_words[19]), Some(3));
            assert_eq!(
                env.tuple_element(raw_words[19], 0)
                    .and_then(|w| w.as_atom()),
                Some(ATOM_TRUE)
            );
            assert_eq!(
                env.tuple_element(raw_words[19], 1)
                    .and_then(|w| env.as_i64(w)),
                Some(-12345)
            );
            assert_eq!(
                env.tuple_element(raw_words[19], 2)
                    .and_then(|w| env.as_u64(w)),
                Some((SMALL_MAX as u64) + 100)
            );
            assert!(env.tuple_element(raw_words[19], 3).is_none());

            let (h, tail) = env.as_cons(raw_words[20]).unwrap();
            assert_eq!(env.as_i64(h), Some(-12345));
            assert!(env.as_cons(tail).is_some());
            assert_eq!(
                env.try_fold_list(raw_words[20], 0, |a, _| Ok::<_, ()>(a + 1)),
                Ok(None)
            );
        })
        .unwrap();
}

#[test]
fn boxed_key_hamt_gc_survival_and_flatmap_ops() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(512, 512);

    let maps_put = CORE_BIF_TABLE
        .iter()
        .find(|e| e.module == "maps" && e.name == "put" && e.arity == 3)
        .expect("maps:put/3")
        .func;
    let maps_remove = CORE_BIF_TABLE
        .iter()
        .find(|e| e.module == "maps" && e.name == "remove" && e.arity == 2)
        .expect("maps:remove/2")
        .func;

    fn update_map_checked(
        env: &mut CoreBifEnv<'_, '_, '_>,
        map: RawWord,
        key: RawWord,
        val: RawWord,
    ) -> Result<RawWord, BifErr> {
        let mut pairs = env.collect_map_pairs(map).ok_or(BifErr::BadMap)?;
        let Some((_, slot)) = pairs
            .iter_mut()
            .find(|(ek, _)| beam_eq_exact_in_heap(&env.ctx.heap, None, *ek, key))
        else {
            return Err(BifErr::BadKey);
        };
        *slot = val;
        build_map_from_unique_pairs(&mut env.ctx.heap, env.meta.atoms, pairs)
    }

    let (mut map_raw, ov) = owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            let mut pairs = Vec::new();
            for i in 0..45i64 {
                let k_str = env.alloc_bytes(format!("key_{i:02}").as_bytes()).unwrap();
                let k_num = env.alloc_i64(i);
                let key = env.alloc_tuple(&[k_num, k_str]).unwrap();
                let val = env.alloc_u64((1u64 << 61) + (i as u64));
                pairs.push((key, val));
            }
            let dup_str = env.alloc_bytes(b"key_05").unwrap();
            let dup_num = env.alloc_i64(5);
            let dup_key = env.alloc_tuple(&[dup_num, dup_str]).unwrap();
            let dup_val = env.alloc_i64(5555);
            pairs.push((dup_key, dup_val));

            let map = env.alloc_map_from_pairs(&pairs).unwrap();
            let k10 = env.alloc_i64(10);
            let b10 = env.alloc_bytes(b"key_10").unwrap();
            let k_upd = env.alloc_tuple(&[k10, b10]).unwrap();
            let v10 = env.alloc_i64(10_000);
            let map = update_map_checked(&mut env, map, k_upd, v10).unwrap();

            let k999 = env.alloc_i64(999);
            let b999 = env.alloc_bytes(b"missing").unwrap();
            let k_missing = env.alloc_tuple(&[k999, b999]).unwrap();
            let v1 = env.alloc_i64(1);
            assert_eq!(
                update_map_checked(&mut env, map, k_missing, v1),
                Err(BifErr::BadKey)
            );

            let k44 = env.alloc_i64(44);
            let b44 = env.alloc_bytes(b"key_44").unwrap();
            let k_rem = env.alloc_tuple(&[k44, b44]).unwrap();
            let map = maps_remove(
                &mut env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, k_rem),
                    BifVal::from_raw_unchecked_call(BIF_RAW, map),
                ],
            )
            .into_result()
            .unwrap()
            .raw(dreamvm_core_bif::BIF_RAW);

            let k44_2 = env.alloc_i64(44);
            let b44_new = env.alloc_bytes(b"key_44_new").unwrap();
            let k_new = env.alloc_tuple(&[k44_2, b44_new]).unwrap();
            let v4444 = env.alloc_i64(4444);
            maps_put(
                &mut env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, k_new),
                    BifVal::from_raw_unchecked_call(BIF_RAW, v4444),
                    BifVal::from_raw_unchecked_call(BIF_RAW, map),
                ],
            )
            .into_result()
            .unwrap()
            .raw(dreamvm_core_bif::BIF_RAW)
        })
        .unwrap();

    // Run 2 Minor GCs so every boxed key pointer moves twice (`Young -> Young -> Old`).
    owner.collect_minor(core::slice::from_mut(&mut map_raw), ov.as_ref());
    drop(ov);
    owner.collect_minor(core::slice::from_mut(&mut map_raw), None);

    owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            let p5_n = env.alloc_i64(5);
            let p5_s = env.alloc_bytes(b"key_05").unwrap();
            let probe5 = env.alloc_tuple(&[p5_n, p5_s]).unwrap();

            let p10_n = env.alloc_i64(10);
            let p10_s = env.alloc_bytes(b"key_10").unwrap();
            let probe10 = env.alloc_tuple(&[p10_n, p10_s]).unwrap();

            let p44_n = env.alloc_i64(44);
            let p44_s = env.alloc_bytes(b"key_44").unwrap();
            let probe44_old = env.alloc_tuple(&[p44_n, p44_s]).unwrap();

            let p44_new_n = env.alloc_i64(44);
            let p44_new_s = env.alloc_bytes(b"key_44_new").unwrap();
            let probe44_new = env.alloc_tuple(&[p44_new_n, p44_new_s]).unwrap();

            // Also exercise <= 32 FlatMap co-sort, duplicate key dedup, update & remove.
            let fk1 = env.alloc_i64(1);
            let fv1 = env.intern_atom("first").unwrap();
            let fk2 = env.alloc_i64(2);
            let fv2 = env.intern_atom("two").unwrap();
            let fk1_dup = env.alloc_i64(1);
            let fv1_dup = env.intern_atom("one").unwrap();
            let flat = env
                .alloc_map_from_pairs(&[(fk2, fv2), (fk1, fv1), (fk1_dup, fv1_dup)])
                .unwrap();
            let fk1_upd = env.alloc_i64(1);
            let fv1_upd = env.intern_atom("updated").unwrap();
            let flat = update_map_checked(&mut env, flat, fk1_upd, fv1_upd).unwrap();
            let fk2_rem = env.alloc_i64(2);
            let flat = maps_remove(
                &mut env,
                &[
                    BifVal::from_raw_unchecked_call(BIF_RAW, fk2_rem),
                    BifVal::from_raw_unchecked_call(BIF_RAW, flat),
                ],
            )
            .into_result()
            .unwrap()
            .raw(dreamvm_core_bif::BIF_RAW);

            assert!(env.is_map(map_raw));
            assert_eq!(env.map_len(map_raw), Some(45));

            let v5 = flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, map_raw, probe5).unwrap();
            assert_eq!(env.as_i64(v5), Some(5555));

            let v10 = flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, map_raw, probe10).unwrap();
            assert_eq!(env.as_i64(v10), Some(10_000));

            assert!(
                flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, map_raw, probe44_old).is_err()
            );

            let v44_new =
                flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, map_raw, probe44_new).unwrap();
            assert_eq!(env.as_i64(v44_new), Some(4444));

            let mut visited = 0usize;
            let res = env.try_for_each_map_entry(map_raw, |_k, _v| {
                visited += 1;
                Ok::<_, ()>(true)
            });
            assert_eq!(res, Ok(Some(45)));
            assert_eq!(visited, 45);

            assert_eq!(env.map_len(flat), Some(1));
            let fv = flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, flat, fk1).unwrap();
            assert!(env.is_atom_str(fv, "updated"));
            assert!(flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, flat, fk2).is_err());
        })
        .unwrap();
}

#[test]
fn overflow_scratch_16_word_slab_and_5000_list_zero_leak() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let base_proc = Processes::live_bytes();
    let base_bin = Binary::live_bytes();

    {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        // Tiny 16-word Young slab forces immediate `OverflowScratch` (`TAG_OVERFLOW`) spill.
        let mut owner = RegionOwner::with_capacity(16, 16);

        let (mut roots, ov) = owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);

                // Verify MAX_ATOM_CHARS > 255 hits `SystemLimit` explicitly.
                let long_atom = "a".repeat(256);
                assert_eq!(env.intern_atom(&long_atom), Err(BifErr::SystemLimit));

                // Build `{stream_ok, [0..5000], <<0xAB:256>>}` inside the 16-word slab.
                let tag = env.intern_atom("stream_ok").unwrap();
                let mut list = RawWord::nil();
                for i in (0..5_000i64).rev() {
                    let elem = env.alloc_i64(i);
                    list = env.alloc_cons(elem, list);
                }
                let bin = env.alloc_bytes(&[0xAB; 256]).unwrap();
                let root = env.alloc_tuple(&[tag, list, bin]).unwrap();

                // Verify live readback across `TAG_OVERFLOW` (`0b111`) inside the same call before GC.
                assert_eq!(root.tag(), TAG_OVERFLOW);
                assert_eq!(env.tuple_len(root), Some(3));
                assert!(env.is_atom_str(env.tuple_element(root, 0).unwrap(), "stream_ok"));
                let list_w = env.tuple_element(root, 1).unwrap();
                let sum = env
                    .try_fold_list(list_w, 0i64, |acc, elem| {
                        Ok::<_, ()>(acc + env.as_i64(elem).unwrap())
                    })
                    .unwrap()
                    .unwrap();
                assert_eq!(sum, (0..5_000i64).sum::<i64>());
                let bin_w = env.tuple_element(root, 2).unwrap();
                assert_eq!(
                    env.as_aligned_bytes(bin_w).unwrap().as_slice(),
                    &[0xAB; 256]
                );
                vec![root]
            })
            .unwrap();

        assert!(
            ov.is_some(),
            "16-word Young slab must allocate OverflowScratch"
        );

        // Evacuate `OverflowScratch` + `Young` via `collect_minor` into `Old`, then drop `ov`.
        owner.collect_minor(&mut roots, ov.as_ref());
        drop(ov);

        let root_after_gc = roots[0];
        owner
            .with_bif_ctx(|ctx| {
                let env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                assert_eq!(env.tuple_len(root_after_gc), Some(3));
                let list_w = env.tuple_element(root_after_gc, 1).unwrap();
                let (count, sum) = env
                    .try_fold_list(list_w, (0usize, 0i64), |(c, s), elem| {
                        Ok::<_, ()>((c + 1, s + env.as_i64(elem).unwrap()))
                    })
                    .unwrap()
                    .unwrap();
                assert_eq!(count, 5_000);
                assert_eq!(sum, 12_497_500);
            })
            .unwrap();
    }

    assert_eq!(Processes::live_bytes(), base_proc);
    assert_eq!(Binary::live_bytes(), base_bin);
}

#[test]
fn otp29_differential_order_eq_and_phash2() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();

    for young_cap in [1024usize, 16usize] {
        let mut owner = RegionOwner::with_capacity(young_cap, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);

                let big_neg = env.alloc_bigint_from_limbs(true, &[0x11, 0x22]).unwrap();
                let int_neg = env.alloc_i64(-10);
                let flt_one = env.alloc_f64(1.0).unwrap();
                let int_one = env.alloc_i64(1);
                let flt_one_half = env.alloc_f64(1.5).unwrap();
                let big_pos = env.alloc_u64((SMALL_MAX as u64) + 50);
                let atom_aaa = env.intern_atom("aaa").unwrap();
                let atom_zzz = env.intern_atom("zzz").unwrap();
                let r1 = env.ctx.heap.alloc_local_ref(1);
                let f1 = alloc_external_fun(&mut env.ctx.heap, &atoms, "aaa", "zzz", 2);
                let port1 = RawWord::port(4, 0);
                let pid1 = RawWord::pid(7, 0);
                let t_empty = env.alloc_tuple(&[]).unwrap();
                let t1_a = env.alloc_i64(1);
                let t1_b = env.intern_atom("a").unwrap();
                let t_two = env.alloc_tuple(&[t1_a, t1_b]).unwrap();
                let m_empty = env.alloc_map_from_pairs(&[]).unwrap();
                let mk1 = env.alloc_i64(1);
                let mv1 = env.alloc_i64(2);
                let m_one = env.alloc_map_from_pairs(&[(mk1, mv1)]).unwrap();
                let nil_v = RawWord::nil();
                let ch1 = env.alloc_i64(1);
                let cons_proper = env.alloc_cons(ch1, nil_v);
                let imp_h = env.alloc_i64(1);
                let imp_t = env.alloc_i64(2);
                let cons_improper = env.alloc_cons(imp_h, imp_t);
                let bin_empty = env.alloc_bytes(&[]).unwrap();
                let bin_abc = env.alloc_bytes(b"abc").unwrap();
                let bs_sub = alloc_bitstring(&mut env.ctx.heap, &[0b1010_0000], 3);

                assert!(beam_eq_arith_in_heap(&env.ctx.heap, None, int_one, flt_one));
                assert!(!beam_eq_exact_in_heap(&env.ctx.heap, None, int_one, flt_one));
                assert_eq!(
                    beam_cmp_in_heap(&env.ctx.heap, Some(&atoms), int_one, flt_one, false),
                    Ordering::Equal
                );
                assert_eq!(
                    beam_cmp_in_heap(&env.ctx.heap, Some(&atoms), int_one, flt_one, true),
                    Ordering::Less
                );

                let ordered = [
                    big_neg,
                    int_neg,
                    int_one,
                    flt_one_half,
                    big_pos,
                    atom_aaa,
                    atom_zzz,
                    r1,
                    f1,
                    port1,
                    pid1,
                    t_empty,
                    t_two,
                    m_empty,
                    m_one,
                    nil_v,
                    cons_improper,
                    cons_proper,
                    bin_empty,
                    bin_abc,
                    bs_sub,
                ];
                for i in 0..ordered.len() {
                    let ti = ordered[i];
                    assert_eq!(
                        beam_cmp_in_heap(&env.ctx.heap, Some(&atoms), ti, ti, false),
                        Ordering::Equal
                    );
                    assert!(beam_eq_exact_in_heap(&env.ctx.heap, None, ti, ti));
                    for &tj in &ordered[(i + 1)..] {
                        assert_eq!(
                            beam_cmp_in_heap(&env.ctx.heap, Some(&atoms), ti, tj, false),
                            Ordering::Less,
                            "rank order failed at young_cap={young_cap} idx={i}"
                        );
                        assert_eq!(
                            beam_cmp_in_heap(&env.ctx.heap, Some(&atoms), tj, ti, false),
                            Ordering::Greater
                        );
                        assert!(!beam_eq_exact_in_heap(&env.ctx.heap, None, ti, tj));
                    }
                }

                let erl_out = run_erl(
                    "L = [-10, 1, 1.5, aaa, zzz, {}, {1, a}, #{}, #{1 => 2}, [], [1|2], [1], <<>>, <<\"abc\">>, <<5:3>>], \
                     OrdOk = (L == lists:sort(L)), \
                     Hashes = [erlang:phash2(X) || X <- L], \
                     RHashes = [erlang:phash2(X, 1024) || X <- L], \
                     io:format(\"~p|~w|~w~n\", [OrdOk, Hashes, RHashes])",
                );
                let parts: Vec<&str> = erl_out.split('|').collect();
                assert_eq!(parts.len(), 3, "unexpected erl output: {erl_out}");
                assert_eq!(parts[0], "true", "OTP 29 rank order sanity failed");

                let parse_u32_list = |s: &str| -> Vec<u32> {
                    s.trim_matches(|c| c == '[' || c == ']')
                        .split(',')
                        .map(|n| n.trim().parse::<u32>().unwrap())
                        .collect()
                };
                let otp_hashes = parse_u32_list(parts[1]);
                let otp_rhashes = parse_u32_list(parts[2]);

                if young_cap >= 1024 {
                    let dream_terms = [
                        int_neg,
                        int_one,
                        flt_one_half,
                        atom_aaa,
                        atom_zzz,
                        t_empty,
                        t_two,
                        m_empty,
                        m_one,
                        nil_v,
                        cons_improper,
                        cons_proper,
                        bin_empty,
                        bin_abc,
                        bs_sub,
                    ];
                    let read = env.turn_read();
                    let dream_hashes: Vec<u32> = dream_terms
                        .iter()
                        .map(|&t| {
                            make_hash2_turn_read(&read, &atoms, t)
                                .unwrap()
                                .0
                                .hash
                                & ((1u32 << 27) - 1)
                        })
                        .collect();
                    let dream_rhashes: Vec<u32> = dream_terms
                        .iter()
                        .map(|&t| make_hash2_turn_read(&read, &atoms, t).unwrap().0.hash % 1024)
                        .collect();
                    assert_eq!(
                        dream_hashes, otp_hashes,
                        "phash2/1 mismatch at young_cap={young_cap}"
                    );
                    assert_eq!(
                        dream_rhashes, otp_rhashes,
                        "phash2/2 mismatch at young_cap={young_cap}"
                    );
                }
            })
            .unwrap();
    }
}

#[test]
fn otp29_referenced_byte_size_match_ctx_i61_boundaries_cross_heap_and_resources() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();

    let erl_ref_sizes = run_erl(
        "Src = \"-module(t_rbs).\\n-export([run/0, id/1]).\\nid(X) -> X.\\nrun() ->\\n  \
         H = id(<<\\\"hello!\\\">>), <<_:4, S16:2/binary, _/bits>> = H,\\n  \
         R = id(list_to_binary(lists:duplicate(180, $a))), <<_:16, RS65:65/binary, _/binary>> = R,\\n  \
         Five = id(5), B3 = <<Five:3>>,\\n  \
         {binary:referenced_byte_size(H), binary:referenced_byte_size(S16), \
          binary:referenced_byte_size(B3), binary:referenced_byte_size(RS65)}.\\n\", \
         {ok, Tokens, _} = erl_scan:string(Src), \
         Split = fun F([], Acc, All) -> lists:reverse([lists:reverse(Acc) | All]); \
                     F([{dot, _}=D | Rest], Acc, All) -> F(Rest, [], [lists:reverse([D | Acc]) | All]); \
                     F([T | Rest], Acc, All) -> F(Rest, [T | Acc], All) end, \
         Forms = [begin {ok, Fm} = erl_parse:parse_form(Ts), Fm end || Ts <- Split(Tokens, [], []), Ts =/= []], \
         {ok, Mod, Bin} = compile:forms(Forms), \
         {module, Mod} = code:load_binary(Mod, \"t_rbs.erl\", Bin), \
         io:format(\"~w~n\", [t_rbs:run()])",
    );
    assert_eq!(erl_ref_sizes, "{6,2,0,180}");

    let mut owner = RegionOwner::with_capacity(512, 256);
    owner
        .with_bif_ctx(|ctx| {
            let inline_bin = alloc_binary_raw(&mut ctx.heap, b"hello!");
            let mctx_inline = bs_start_match_raw(&mut ctx.heap, inline_bin).unwrap();
            let _ = bs_get_u16_be_raw(&mut ctx.heap, mctx_inline).unwrap();

            let refc_bin = alloc_binary_raw(&mut ctx.heap, &[0xAB; 128]);
            let mctx_refc = bs_start_match_raw(&mut ctx.heap, refc_bin).unwrap();
            let _ = bs_get_u16_be_raw(&mut ctx.heap, mctx_refc).unwrap();

            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);

            assert!(env.is_binary(mctx_inline));
            assert_eq!(env.bit_size(mctx_inline), Some(32));
            assert_eq!(
                bitstring_referenced_byte_size_raw(&env.ctx.heap, mctx_inline),
                Ok(4)
            );
            assert_eq!(
                env.as_aligned_bytes(mctx_inline).unwrap().as_slice(),
                b"llo!"
            );
            assert_eq!(
                env.copy_aligned_bitstring_bytes(mctx_inline).unwrap(),
                b"llo!"
            );

            let llo_bin = env.alloc_bytes(b"llo!").unwrap();
            let llo_sub = sub_bitstring_slice_raw(&mut env.ctx.heap, inline_bin, 16, 32).unwrap();
            let bs_masked = alloc_bitstring(&mut env.ctx.heap, &[0b1011_1111], 3);
            let bs_clean = alloc_bitstring(&mut env.ctx.heap, &[0b1010_0000], 3);
            let refc_sub = sub_bitstring_slice_raw(&mut env.ctx.heap, refc_bin, 16, 32).unwrap();

            assert!(beam_eq_exact_in_heap(
                &env.ctx.heap,
                None,
                bs_masked,
                bs_clean
            ));
            let read = env.turn_read();
            assert_eq!(
                make_hash2_turn_read(&read, &atoms, bs_masked)
                    .unwrap()
                    .0
                    .hash,
                make_hash2_turn_read(&read, &atoms, bs_clean)
                    .unwrap()
                    .0
                    .hash
            );
            assert_eq!(
                make_hash2_turn_read(&read, &atoms, llo_sub).unwrap().0.hash,
                make_hash2_turn_read(&read, &atoms, llo_bin).unwrap().0.hash
            );

            assert_eq!(
                bitstring_referenced_byte_size_raw(&env.ctx.heap, refc_sub),
                Ok(128)
            );
            assert!(matches!(
                env.as_aligned_bytes(refc_sub).unwrap(),
                AlignedBytes::Shared { ref arc, ref range } if arc[range.clone()] == [0xAB; 4]
            ));

            assert!(env.is_binary(mctx_refc));
            assert_eq!(env.bit_size(mctx_refc), Some(126 * 8));
            assert_eq!(
                bitstring_referenced_byte_size_raw(&env.ctx.heap, mctx_refc),
                Ok(128)
            );
            assert!(matches!(
                env.as_aligned_bytes(mctx_refc).unwrap(),
                AlignedBytes::Shared { ref arc, ref range }
                    if range.len() == 126 && arc[range.start] == 0xAB
            ));

            let min_small = env.alloc_i64(SMALL_MIN);
            let min_minus_1 = env.alloc_i64(SMALL_MIN - 1);
            let max_small = env.alloc_i64(SMALL_MAX);
            let max_plus_1 = env.alloc_i64(SMALL_MAX + 1);
            let i64_min = env.alloc_i64(i64::MIN);
            let i64_max = env.alloc_i64(i64::MAX);
            let u64_max = env.alloc_u64(u64::MAX);

            assert_eq!(min_small.tag(), TAG_SMALL);
            assert_eq!(max_small.tag(), TAG_SMALL);
            assert_eq!(min_minus_1.tag(), TAG_BOXED);
            assert_eq!(max_plus_1.tag(), TAG_BOXED);
            assert_eq!(env.as_i64(min_small), Some(SMALL_MIN));
            assert_eq!(env.as_i64(min_minus_1), Some(SMALL_MIN - 1));
            assert_eq!(env.as_i64(max_plus_1), Some(SMALL_MAX + 1));
            assert_eq!(env.as_u64(max_plus_1), Some((SMALL_MAX + 1).unsigned_abs()));
            assert_eq!(env.as_i64(i64_min), Some(i64::MIN));
            assert_eq!(env.as_i64(i64_max), Some(i64::MAX));
            assert_eq!(env.as_u64(u64_max), Some(u64::MAX));
            assert_eq!(env.as_i64(u64_max), None);
        })
        .unwrap();

    // Out-of-order interned atom comparison via `AtomTable` resolution.
    let atoms_a = AtomTable::with_bootstrap();
    let _ = atoms_a.intern("zzz_first_interned");
    let _ = atoms_a.intern("aaa_second_interned");

    let mut owner_a = RegionOwner::with_capacity(256, 64);
    owner_a
        .with_bif_ctx(|ctx_a| {
            let mut env_a = CoreBifEnv::with_defaults(ctx_a, RawWord::pid(1, 0), &atoms_a, &ets);
            let bin_same = env_a.alloc_bytes(b"same_key").unwrap();
            let atom_z = env_a.intern_atom("zzz_first_interned").unwrap();
            let atom_a = env_a.intern_atom("aaa_second_interned").unwrap();
            assert!(atom_z.as_atom().unwrap() < atom_a.as_atom().unwrap());
            let key_z = env_a.alloc_tuple(&[bin_same, atom_z]).unwrap();
            let key_a = env_a.alloc_tuple(&[bin_same, atom_a]).unwrap();
            let int_one = env_a.alloc_i64(1);
            let flt_one = env_a.alloc_f64(1.0).unwrap();

            let read = env_a.turn_read();
            assert!(beam_eq_exact(read, None, key_a, key_a));
            assert!(!beam_eq_exact(read, None, key_a, key_z));
            assert_eq!(
                beam_cmp(read, Some(&atoms_a), key_a, key_z, false),
                Ordering::Less
            );
            assert!(beam_eq_arith(read, None, int_one, flt_one));
            assert!(!beam_eq_exact(read, None, int_one, flt_one));
            assert_eq!(
                beam_cmp(read, Some(&atoms_a), int_one, flt_one, true),
                Ordering::Less
            );
        })
        .unwrap();

    // `SharedColdResourceTable` handle lifetime + `retire_handle` + `drain_finalizers`.
    let dtor_ran = Arc::new(AtomicBool::new(false));
    let shared_tbl = SharedColdResourceTable::new();
    let mut res_owner = RegionOwner::with_capacity(128, 64);

    res_owner
        .with_bif_ctx(|ctx| {
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
            env.meta.resources = &shared_tbl;
            let dtor_flag = Arc::clone(&dtor_ran);
            let (handle_word, res_arc) = env.alloc_resource_arc(
                Arc::new(4242u64),
                Some(Box::new(move |_| {
                    dtor_flag.store(true, AtomicOrd::SeqCst);
                })),
            );
            let id = res_arc.handle().expect("allocated handle id");
            assert!(shared_tbl.retire_handle(id));
            shared_tbl.drain_finalizers();
            assert!(!dtor_ran.load(AtomicOrd::SeqCst));
            assert_eq!(*res_arc, 4242);
            // Slot retired, so reading by cold handle returns `None` while `ResourceArc` keeps data live.
            assert!(env.with_resource::<u64, _>(handle_word, |v| *v).is_none());
            drop(res_arc);
        })
        .unwrap();

    shared_tbl.drain_finalizers();
    assert!(
        dtor_ran.load(AtomicOrd::SeqCst),
        "destructor must fire once retired ResourceArc drops"
    );
}

#[test]
fn hd_tl_and_websocket_mask_fast_and_cold_paths() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut owner = RegionOwner::with_capacity(256, 64);
    owner
        .with_bif_ctx(|ctx| {
            let cell = ctx.cons(BifVal::small(BIF_RAW, 1), BifVal::small(BIF_RAW, 2));
            assert_eq!(
                bif_hd(ctx, cell).into_result(),
                Ok(BifVal::small(BIF_RAW, 1))
            );
            assert_eq!(
                bif_tl(ctx, cell).into_result(),
                Ok(BifVal::small(BIF_RAW, 2))
            );
            let not_list = BifVal::small(BIF_RAW, 7);
            assert_eq!(bif_hd(ctx, not_list).into_result(), Err(BifErr::BadArg));
            assert_eq!(bif_tl(ctx, not_list).into_result(), Err(BifErr::BadArg));

            let mask = 0x1234_5678_u32;
            let expect = |bytes: &[u8]| -> Vec<u8> {
                let m = mask.to_be_bytes();
                bytes
                    .iter()
                    .enumerate()
                    .map(|(i, b)| b ^ m[i & 3])
                    .collect()
            };
            // A heap binary takes the in-place fast path; a larger binary the cold path.
            for len in [11, ON_HEAP_BIN_LIMIT + 9] {
                let payload: Vec<u8> = (0..len).map(|i| i as u8).collect();
                let bin = ctx.binary(&payload);
                let out = bif_ws_mask_xor4(ctx, bin, mask).into_result().unwrap();
                assert_eq!(
                    extract_aligned_bytes_in_heap(&ctx.heap, out.raw(dreamvm_core_bif::BIF_RAW)),
                    Some(expect(&payload)),
                    "{len}-byte payload"
                );
            }
        })
        .unwrap();
}
