#![forbid(unsafe_code)]

use core::cmp::Ordering;
use core::mem::size_of;
use core::task::{Context, Poll, Waker};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrd};
use std::sync::{Arc, Mutex};

use dreamvm_core_bif::compat_v1_shim::{
    BifColdOutcome, COLD_ERR_CODE, CompatBifArgs, CompatBuildErr, CompatBuilt,
    CompatExceptionReason, CompatExceptionSpec, CompatIntegerSignMagnitude, CompatLoaderFileSource,
    CompatMailboxAwait, CompatNativeCall, CompatNumber, CompatOutcome, CompatProcessCtx,
    CompatTermRef, CompatV1BifKind, CoreTrapResume, CoreYieldStep, CoreYieldingBif, ExcClass,
    RegionOwnerCompatExt, StandaloneCompatProcessHost, compat_cursor_tuple_probe,
    compat_stateless_bif_add_probe, dispatch_stateless_v1, dispatch_v1_as_core_bif,
    take_pending_cold_outcome, with_compat_call,
};
use dreamvm_core_bif::nif_rustler_bridge::{ResourceTableRef, is_immediate_word};
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifFn};
use dreamvm_core_bif::{BifCtx, BifErr, BifRet, BifVal, RegionOwnerBifExt};
use dreamvm_core_heap::bs_match::{bs_get_u16_be_raw, bs_start_match_raw};
use dreamvm_core_heap::cold_resources::{
    ColdResourceTable, MagicRefPayload, SharedColdResourceTable,
};
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::{AllocCategory, Binary, Processes, RegionOwner};
use dreamvm_core_word::{
    ATOM_OK, AtomTable, RawWord, SMALL_MAX, SMALL_MIN, TAG_BOXED, TAG_CONS, TAG_OVERFLOW,
    TAG_SMALL, TAG_TUPLE,
};

static ORIGIN_LOCK: Mutex<()> = Mutex::new(());

fn run_erl(eval: &str) -> String {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if let Ok(out) = Command::new("mise")
        .current_dir(&repo_root)
        .args([
            "exec",
            "--",
            "erl",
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
        && out.status.success()
    {
        return String::from_utf8_lossy(&out.stdout).trim().to_string();
    }
    let out = Command::new("erl")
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
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn safe_waker() -> &'static Waker {
    Waker::noop()
}

#[test]
fn abi_sizes_cold_sentinel_and_zero_alloc_fast_paths() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(size_of::<CompatOutcome<'static>>(), 8);
    assert_eq!(size_of::<CompatTermRef<'static>>(), 16);
    assert_eq!(size_of::<CompatBuilt<'static>>(), 8);
    assert_eq!(size_of::<BifRet<'static>>(), 8);

    // Guardrail 3: `TAG_OVERFLOW` (`0b111`) is NOT immediate!
    assert!(is_immediate_word(RawWord::small(0)));
    assert!(is_immediate_word(RawWord::atom(ATOM_OK)));
    assert!(is_immediate_word(RawWord::nil()));
    assert!(!is_immediate_word(RawWord::overflow_ref(TAG_BOXED, 0)));
    assert!(!is_immediate_word(RawWord::overflow_ref(TAG_CONS, 2)));
    assert!(!is_immediate_word(RawWord::overflow_ref(TAG_TUPLE, 4)));

    let cold_ret = CompatOutcome::cold();
    assert!(cold_ret.is_err());
    assert!(cold_ret.is_cold());
    assert_eq!(COLD_ERR_CODE, 6);

    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(64, 64);
    let (ret, ov) = owner
        .with_bif_ctx(|ctx| {
            let args = [BifVal::small(19), BifVal::small(23)];
            let res = compat_stateless_bif_add_probe(ctx, &args);
            assert!(!res.is_err());
            assert_eq!(res.into_result().unwrap().as_small(), Some(42));

            let bad = compat_stateless_bif_add_probe(ctx, &[BifVal::small(1)]);
            assert_eq!(bad.into_result(), Err(BifErr::BadArg));

            let tup_ret = compat_cursor_tuple_probe(ctx, BifVal::small(100), BifVal::small(200));
            assert!(!tup_ret.is_err());
            tup_ret.into_result().unwrap().raw()
        })
        .unwrap();
    assert!(ov.is_none());

    owner
        .with_bif_ctx(|ctx| {
            with_compat_call(
                ctx,
                &atoms,
                ResourceTableRef::None,
                None,
                1000,
                &[BifVal::from_raw_unchecked_call(ret)],
                |call, args| {
                    let len = args.with_term_ref(0, |t| {
                        assert_eq!(t.tuple_len(), Some(3));
                        assert_eq!(t.tuple_element(0).unwrap().as_atom_id(), Some(ATOM_OK));
                        assert_eq!(t.tuple_element(1).unwrap().as_i64(), Some(100));
                        assert_eq!(t.tuple_element(2).unwrap().as_i64(), Some(200));
                        t.tuple_len().unwrap()
                    });
                    assert_eq!(len, Ok(3));
                    assert!(call.frame().take_cold_outcome().is_none());
                    let _ = call.return_ok();
                },
            );
        })
        .unwrap();
}

#[test]
fn cold_outcome_variants_exception_yield_trap_mailbox_exit_apply() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(128, 128);

    // 1. NotHandled, badarg_culprit, badarith, function_clause, raise, raise_badmap, raise_badfield, raise_user
    owner
        .with_bif_ctx(|ctx| {
            fn bif_not_handled<'c>(
                call: &mut CompatNativeCall<'c>,
                _args: CompatBifArgs<'c>,
            ) -> CompatOutcome<'c> {
                call.not_handled()
            }
            let mut cold = None;
            let ret = dispatch_stateless_v1(
                ctx,
                &atoms,
                ResourceTableRef::None,
                &[],
                Some(&mut cold),
                bif_not_handled,
            );
            assert_eq!(ret, CompatOutcome::cold_bif_ret());
            assert!(matches!(cold.as_deref(), Some(BifColdOutcome::NotHandled)));

            fn bif_culprit<'c>(
                call: &mut CompatNativeCall<'c>,
                _args: CompatBifArgs<'c>,
            ) -> CompatOutcome<'c> {
                call.badarg_culprit(1)
            }
            let mut cold = None;
            let ret = dispatch_stateless_v1(
                ctx,
                &atoms,
                ResourceTableRef::None,
                &[BifVal::small(1), BifVal::nil()],
                Some(&mut cold),
                bif_culprit,
            );
            assert!(ret.is_err());
            assert!(matches!(
                cold.as_deref(),
                Some(BifColdOutcome::Exception {
                    class: ExcClass::Error,
                    culprit_idx: Some(1),
                    spec: Some(CompatExceptionSpec::Badarg),
                    ..
                })
            ));

            fn bif_badarith<'c>(
                call: &mut CompatNativeCall<'c>,
                _args: CompatBifArgs<'c>,
            ) -> CompatOutcome<'c> {
                call.badarith()
            }
            let mut cold = None;
            let _ = dispatch_stateless_v1(
                ctx,
                &atoms,
                ResourceTableRef::None,
                &[],
                Some(&mut cold),
                bif_badarith,
            );
            assert!(matches!(
                cold.as_deref(),
                Some(BifColdOutcome::Exception {
                    class: ExcClass::Error,
                    spec: Some(CompatExceptionSpec::Badarith),
                    ..
                })
            ));

            fn bif_badfield<'c>(
                call: &mut CompatNativeCall<'c>,
                args: CompatBifArgs<'c>,
            ) -> CompatOutcome<'c> {
                let m = call.intern_atom("mod_x").unwrap();
                let r = call.intern_atom("rec_y").unwrap();
                args.with_term_ref(0, |f| call.raise_badfield(m, r, f))
                    .unwrap()
            }
            let mut cold = None;
            let _ = dispatch_stateless_v1(
                ctx,
                &atoms,
                ResourceTableRef::None,
                &[BifVal::small(7)],
                Some(&mut cold),
                bif_badfield,
            );
            assert!(matches!(
                cold.as_deref(),
                Some(BifColdOutcome::Exception {
                    class: ExcClass::Error,
                    reason_detached_or_raw: CompatExceptionReason::Badfield { .. },
                    spec: Some(CompatExceptionSpec::Badfield),
                    ..
                })
            ));

            fn bif_raise_user<'c>(
                call: &mut CompatNativeCall<'c>,
                _args: CompatBifArgs<'c>,
            ) -> CompatOutcome<'c> {
                let info = call.build(|b| b.nil()).unwrap();
                call.raise_user(ExcClass::Throw, 0, Some(1), Some(info), true)
            }
            let mut cold = None;
            let _ = dispatch_stateless_v1(
                ctx,
                &atoms,
                ResourceTableRef::None,
                &[BifVal::atom(ATOM_OK), BifVal::nil()],
                Some(&mut cold),
                bif_raise_user,
            );
            assert!(matches!(
                cold.as_deref(),
                Some(BifColdOutcome::Exception {
                    class: ExcClass::Throw,
                    reason_detached_or_raw: CompatExceptionReason::UserRaise {
                        reason_arg: 0,
                        top_frame_args_arg: Some(1),
                        has_arglist: true,
                        ..
                    },
                    spec: Some(CompatExceptionSpec::UserRaise),
                    ..
                })
            ));
        })
        .unwrap();

    // 2. Yield(Box<dyn CoreYieldingBif>)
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
            fn bif_yield<'c>(
                call: &mut CompatNativeCall<'c>,
                _args: CompatBifArgs<'c>,
            ) -> CompatOutcome<'c> {
                call.charge_extra_reductions(5);
                assert!(call.reductions_remaining() > 0);
                call.yield_bif(Box::new(SumYield {
                    remaining: 10,
                    acc: 0,
                }))
            }
            let mut cold = None;
            let ret = dispatch_stateless_v1(
                ctx,
                &atoms,
                ResourceTableRef::None,
                &[],
                Some(&mut cold),
                bif_yield,
            );
            assert_eq!(ret, CompatOutcome::cold_bif_ret());
            let Some(BifColdOutcome::Yield(mut cont)) = cold.map(|b| *b) else {
                panic!("expected Yield");
            };
            let mut res_tbl = ColdResourceTable::new();
            assert!(matches!(
                cont.step(ctx, &atoms, &mut res_tbl, 4),
                CoreYieldStep::Yielded { reductions: 4 }
            ));
            assert!(matches!(
                cont.step(ctx, &atoms, &mut res_tbl, 10),
                CoreYieldStep::Complete { result, reductions: 6 } if result == RawWord::small(55)
            ));
        })
        .unwrap();

    // 3. TrapFuture(Pin<Box<dyn Future<Output = CoreTrapResume> + Send>>)
    owner
        .with_bif_ctx(|ctx| {
            fn bif_trap<'c>(
                call: &mut CompatNativeCall<'c>,
                _args: CompatBifArgs<'c>,
            ) -> CompatOutcome<'c> {
                call.trap_future(Box::pin(async {
                    CoreTrapResume::Build(Box::new(|c, _, _| {
                        let b = c.binary(b"async_ok");
                        BifRet::ok(b)
                    }))
                }))
            }
            let mut cold = None;
            let _ = dispatch_stateless_v1(
                ctx,
                &atoms,
                ResourceTableRef::None,
                &[],
                Some(&mut cold),
                bif_trap,
            );
            let Some(BifColdOutcome::TrapFuture(mut fut)) = cold.map(|b| *b) else {
                panic!("expected TrapFuture");
            };
            let waker = safe_waker();
            let mut cx = Context::from_waker(waker);
            let Poll::Ready(CoreTrapResume::Build(build_fn)) = fut.as_mut().poll(&mut cx) else {
                panic!("expected Ready(Build)");
            };
            let mut res_tbl = ColdResourceTable::new();
            let resumed = build_fn(ctx, &atoms, &mut res_tbl);
            assert!(!resumed.is_err());
        })
        .unwrap();

    // 4. AwaitMailbox + ExitCallingSelf + bare CoreBifFn TLS cold outcome fallback
    owner
        .with_bif_ctx(|ctx| {
            fn bif_mailbox<'c>(
                call: &mut CompatNativeCall<'c>,
                _args: CompatBifArgs<'c>,
            ) -> CompatOutcome<'c> {
                call.await_mailbox(CompatMailboxAwait {
                    target_pid: RawWord::local_pid(0, 1, 77),
                    timeout_ms: Some(500),
                    resume: Box::new(|_, msg| match msg {
                        Some(w) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
                        None => BifRet::err(BifErr::BadArg),
                    }),
                })
            }
            let ets = EtsRegistry::new();
            let mut env = CoreBifEnv {
                ctx,
                self_pid: RawWord::local_pid(0, 1, 1),
                atoms: &atoms,
                ets: &ets,
                bad_culprit: RawWord::NIL,
            };
            let ret = dispatch_v1_as_core_bif(
                &mut env,
                &[],
                CompatV1BifKind::Stateless(bif_mailbox),
                None,
            );
            assert_eq!(ret, CompatOutcome::cold_bif_ret());
            let Some(BifColdOutcome::AwaitMailbox(wait)) = take_pending_cold_outcome().map(|b| *b)
            else {
                panic!("expected TLS AwaitMailbox");
            };
            assert_eq!(wait.timeout_ms, Some(500));
            let r = (wait.resume)(env.ctx, Some(RawWord::small(99)));
            assert_eq!(r.into_result().unwrap().as_small(), Some(99));

            fn bif_exit_self<'c>(
                call: &mut CompatNativeCall<'c>,
                _args: CompatBifArgs<'c>,
            ) -> CompatOutcome<'c> {
                call.exit_calling_self()
            }
            let ret2 = dispatch_v1_as_core_bif(
                &mut env,
                &[],
                CompatV1BifKind::Stateless(bif_exit_self),
                None,
            );
            assert_eq!(ret2, CompatOutcome::cold_bif_ret());
            assert!(matches!(
                take_pending_cold_outcome().as_deref(),
                Some(BifColdOutcome::ExitCallingSelf)
            ));
        })
        .unwrap();
}

#[test]
fn term_ref_full_surface_and_builders() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();
    let mut resources = ColdResourceTable::new();
    let mut owner = RegionOwner::with_capacity(256, 64);

    #[derive(Debug, PartialEq)]
    struct MyRes(u64);

    let (raw_words, ov) = owner
        .with_compat_frame(
            &atoms,
            ResourceTableRef::BorrowedMut(&mut resources),
            Some(RawWord::pid(1, 0)),
            |call| {
                let mut b = call.builder();

                let t_nil = b.nil().unwrap();
                let t_true = b.bool(true).unwrap();
                let t_false = b.bool(false).unwrap();
                let t_atom = b.atom_str("custom_v1_atom").unwrap();
                let t_small = b.i64(-12345).unwrap();
                let t_big_u64 = b.u64((SMALL_MAX as u64) + 100).unwrap();
                let t_big_neg = b.bigint_from_limbs(true, &[1, 2]).unwrap();
                let t_f64 = b.f64(3.25).unwrap();
                let t_pid = b.pid(42, 1).unwrap();
                let t_port = b.port(7, 0).unwrap();
                let t_ref = b.local_ref(999).unwrap();
                let t_small_bin = b.bytes(b"hello!").unwrap();
                let t_refc_bin = b.bytes(&[0xAB; 128]).unwrap();
                let t_bits = b.bitstring(&[0b1010_0000], 3).unwrap();
                let t_unaligned_whole = b.sub_bitstring(t_small_bin, 4, 16).unwrap();
                let t_charlist = b.string_charlist("λA").unwrap();
                let t_ext_fun = b.external_fun("lists", "reverse", 1).unwrap();
                let t_res = b.resource(MyRes(777)).unwrap();
                let t_magic = b
                    .magic_ref(MagicRefPayload::Custom {
                        kind_tag: 9,
                        data: Arc::new("magic_val".to_owned()),
                    })
                    .unwrap();
                let t_tuple = b.tuple(&[t_true, t_small, t_big_u64]).unwrap();
                let t_improper = b.improper_list(&[t_small, t_true], t_atom).unwrap();

                assert!(b.f64(f64::NAN).is_err());
                assert!(b.f64(f64::INFINITY).is_err());
                assert_eq!(
                    b.atom_str(&"x".repeat(256)),
                    Err(CompatBuildErr::SystemLimit)
                );

                vec![
                    t_nil.raw(),             // 0
                    t_true.raw(),            // 1
                    t_false.raw(),           // 2
                    t_atom.raw(),            // 3
                    t_small.raw(),           // 4
                    t_big_u64.raw(),         // 5
                    t_big_neg.raw(),         // 6
                    t_f64.raw(),             // 7
                    t_pid.raw(),             // 8
                    t_port.raw(),            // 9
                    t_ref.raw(),             // 10
                    t_small_bin.raw(),       // 11
                    t_refc_bin.raw(),        // 12
                    t_bits.raw(),            // 13
                    t_unaligned_whole.raw(), // 14
                    t_charlist.raw(),        // 15
                    t_ext_fun.raw(),         // 16
                    t_res.raw(),             // 17
                    t_magic.raw(),           // 18
                    t_tuple.raw(),           // 19
                    t_improper.raw(),        // 20
                ]
            },
        )
        .unwrap();
    assert!(ov.is_none());

    owner
        .with_bif_ctx(|ctx| {
            let vals: Vec<BifVal<'_>> = raw_words
                .iter()
                .map(|&r| BifVal::from_raw_unchecked_call(r))
                .collect();
            with_compat_call(
                ctx,
                &atoms,
                ResourceTableRef::BorrowedMut(&mut resources),
                Some(RawWord::local_pid(0, 1, 5)),
                1000,
                &vals,
                |_call, args| {
                    args.with_term_ref(0, |t| {
                        assert!(t.is_nil());
                        assert!(t.is_list());
                        assert_eq!(
                            t.try_fold_list(0i64, |a, _| Ok::<_, ()>(a + 1)),
                            Ok(Some(0))
                        );
                    })
                    .unwrap();

                    args.with_term_ref(1, |t| assert_eq!(t.as_bool(), Some(true)))
                        .unwrap();
                    args.with_term_ref(2, |t| assert_eq!(t.as_bool(), Some(false)))
                        .unwrap();
                    args.with_term_ref(3, |t| {
                        assert!(t.is_atom_str("custom_v1_atom"));
                        assert!(!t.is_atom_str("other"));
                        assert_eq!(t.as_atom_str().as_deref(), Some("custom_v1_atom"));
                    })
                    .unwrap();
                    args.with_term_ref(4, |t| {
                        assert!(t.is_integer());
                        assert!(t.is_number());
                        assert!(!t.is_float());
                        assert_eq!(t.as_i64(), Some(-12345));
                        assert_eq!(t.as_isize(), Some(-12345));
                        assert_eq!(t.as_u64(), None);
                        assert_eq!(
                            t.integer_sign_magnitude(),
                            CompatIntegerSignMagnitude::Negative(12345)
                        );
                    })
                    .unwrap();
                    args.with_term_ref(5, |t| {
                        assert!(t.is_integer());
                        assert_eq!(t.as_u64(), Some((SMALL_MAX as u64) + 100));
                        assert_eq!(
                            t.as_integer_sign_magnitude(),
                            Some((false, vec![(SMALL_MAX as u64) + 100]))
                        );
                        assert_eq!(t.as_number_f64(), Some(((SMALL_MAX as u64) + 100) as f64));
                    })
                    .unwrap();
                    args.with_term_ref(6, |t| {
                        assert!(t.is_integer());
                        assert_eq!(t.as_i64(), None);
                        assert_eq!(t.as_integer_sign_magnitude(), Some((true, vec![1, 2])));
                        assert_eq!(
                            t.integer_sign_magnitude(),
                            CompatIntegerSignMagnitude::NegativeOverflow
                        );
                        assert!(matches!(
                            t.as_number(),
                            Some(CompatNumber::BigInt { negative: true, .. })
                        ));
                    })
                    .unwrap();
                    args.with_term_ref(7, |t| {
                        assert!(t.is_float());
                        assert!(t.is_number());
                        assert!(!t.is_integer());
                        assert_eq!(t.as_f64(), Some(3.25));
                    })
                    .unwrap();
                    args.with_term_ref(8, |t| assert!(t.is_pid())).unwrap();
                    args.with_term_ref(9, |t| assert!(t.is_port())).unwrap();
                    args.with_term_ref(10, |t| assert!(t.is_ref())).unwrap();
                    args.with_term_ref(11, |t| {
                        assert!(t.is_binary());
                        assert!(t.is_bitstring());
                        assert_eq!(t.bit_size(), Some(48));
                        assert_eq!(t.referenced_byte_size(), Some(6));
                        assert_eq!(t.as_aligned_bytes().unwrap().as_ref(), b"hello!");
                    })
                    .unwrap();
                    args.with_term_ref(12, |t| {
                        assert!(t.is_binary());
                        assert_eq!(t.bit_size(), Some(128 * 8));
                        let cow = t.as_aligned_bytes().unwrap();
                        assert!(matches!(cow, std::borrow::Cow::Borrowed(_)));
                        assert_eq!(cow.len(), 128);
                    })
                    .unwrap();
                    args.with_term_ref(13, |t| {
                        assert!(!t.is_binary());
                        assert!(t.is_bitstring());
                        assert_eq!(t.bit_size(), Some(3));
                        assert_eq!(t.referenced_byte_size(), Some(0));
                        assert!(t.as_aligned_bytes().is_none());
                        assert!(t.copy_aligned_bitstring_bytes().is_none());
                    })
                    .unwrap();
                    args.with_term_ref(14, |t| {
                        assert!(t.is_binary());
                        assert_eq!(t.bit_size(), Some(16));
                        assert_eq!(t.referenced_byte_size(), Some(2));
                        let copied = t.copy_aligned_bitstring_bytes().unwrap();
                        assert_eq!(copied, vec![0x86, 0x56]);
                    })
                    .unwrap();
                    args.with_term_ref(15, |t| {
                        let sum = t
                            .try_fold_list(Vec::new(), |mut v, elem| {
                                v.push(elem.as_i64().unwrap());
                                Ok::<_, ()>(v)
                            })
                            .unwrap()
                            .unwrap();
                        assert_eq!(sum, vec!['λ' as i64, 'A' as i64]);
                    })
                    .unwrap();
                    args.with_term_ref(16, |t| assert!(t.is_fun())).unwrap();
                    args.with_term_ref(17, |t| {
                        assert!(t.is_ref());
                        assert_eq!(t.with_resource::<MyRes, _>(|r| r.0), Some(777));
                        assert_eq!(t.get_resource::<MyRes>().unwrap().0, 777);
                    })
                    .unwrap();
                    args.with_term_ref(18, |t| {
                        assert!(matches!(
                            t.get_magic(),
                            Some(MagicRefPayload::Custom { kind_tag: 9, .. })
                        ));
                    })
                    .unwrap();
                    args.with_term_ref(19, |t| {
                        assert!(t.is_tuple());
                        assert_eq!(t.tuple_len(), Some(3));
                        assert_eq!(t.tuple_element(0).unwrap().as_bool(), Some(true));
                        assert_eq!(t.tuple_element(1).unwrap().as_i64(), Some(-12345));
                        assert_eq!(
                            t.tuple_element(2).unwrap().as_u64(),
                            Some((SMALL_MAX as u64) + 100)
                        );
                        assert!(t.tuple_element(3).is_none());
                    })
                    .unwrap();
                    args.with_term_ref(20, |t| {
                        let (h, tail) = t.list_head_tail().unwrap();
                        assert_eq!(h.as_i64(), Some(-12345));
                        assert!(tail.list_head_tail().is_some());
                        assert_eq!(t.try_fold_list(0, |a, _| Ok::<_, ()>(a + 1)), Ok(None));
                    })
                    .unwrap();
                },
            );
        })
        .unwrap();
}

#[test]
fn boxed_key_hamt_gc_survival_and_flatmap_ops() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(512, 512);

    let (mut map_raw, ov) = owner
        .with_compat_frame(&atoms, ResourceTableRef::None, None, |call| {
            let mut b = call.builder();
            let mut pairs = Vec::new();
            for i in 0..45i64 {
                let k_str = b.bytes(format!("key_{i:02}").as_bytes()).unwrap();
                let k_num = b.i64(i).unwrap();
                let key = b.tuple(&[k_num, k_str]).unwrap();
                let val = b.u64((1u64 << 61) + (i as u64)).unwrap();
                pairs.push((key, val));
            }
            let dup_str = b.bytes(b"key_05").unwrap();
            let dup_num = b.i64(5).unwrap();
            let dup_key = b.tuple(&[dup_num, dup_str]).unwrap();
            let dup_val = b.i64(5555).unwrap();
            pairs.push((dup_key, dup_val));

            let map = b.map_from_pairs(&pairs).unwrap();
            let k10 = b.i64(10).unwrap();
            let b10 = b.bytes(b"key_10").unwrap();
            let k_upd = b.tuple(&[k10, b10]).unwrap();
            let v10 = b.i64(10_000).unwrap();
            let map = b.map_update(map, k_upd, v10).unwrap();

            let k999 = b.i64(999).unwrap();
            let b999 = b.bytes(b"missing").unwrap();
            let k_missing = b.tuple(&[k999, b999]).unwrap();
            let v1 = b.i64(1).unwrap();
            assert_eq!(
                b.map_update(map, k_missing, v1),
                Err(CompatBuildErr::BadKey)
            );

            let k44 = b.i64(44).unwrap();
            let b44 = b.bytes(b"key_44").unwrap();
            let k_rem = b.tuple(&[k44, b44]).unwrap();
            let map = b.map_remove(map, k_rem).unwrap();

            let k44_2 = b.i64(44).unwrap();
            let b44_new = b.bytes(b"key_44_new").unwrap();
            let k_new = b.tuple(&[k44_2, b44_new]).unwrap();
            let v4444 = b.i64(4444).unwrap();
            b.map_put(map, k_new, v4444).unwrap().raw()
        })
        .unwrap();

    // Run 2 Minor GCs so every boxed key pointer address moves twice (`Young -> Young -> Old`)!
    owner.collect_minor(core::slice::from_mut(&mut map_raw), ov.as_ref());
    drop(ov);
    owner.collect_minor(core::slice::from_mut(&mut map_raw), None);

    owner
        .with_bif_ctx(|ctx| {
            let map_val = BifVal::from_raw_unchecked_call(map_raw);
            with_compat_call(
                ctx,
                &atoms,
                ResourceTableRef::None,
                None,
                1000,
                &[map_val],
                |call, args| {
                    let mut b = call.builder();
                    let p5_n = b.i64(5).unwrap();
                    let p5_s = b.bytes(b"key_05").unwrap();
                    let probe5 = b.tuple(&[p5_n, p5_s]).unwrap();

                    let p10_n = b.i64(10).unwrap();
                    let p10_s = b.bytes(b"key_10").unwrap();
                    let probe10 = b.tuple(&[p10_n, p10_s]).unwrap();

                    let p44_n = b.i64(44).unwrap();
                    let p44_s = b.bytes(b"key_44").unwrap();
                    let probe44_old = b.tuple(&[p44_n, p44_s]).unwrap();

                    let p44_new_n = b.i64(44).unwrap();
                    let p44_new_s = b.bytes(b"key_44_new").unwrap();
                    let probe44_new = b.tuple(&[p44_new_n, p44_new_s]).unwrap();

                    // Also exercise <= 32 FlatMap co-sort, duplicate key dedup, update & remove.
                    let fk1 = b.i64(1).unwrap();
                    let fv1 = b.atom_str("first").unwrap();
                    let fk2 = b.i64(2).unwrap();
                    let fv2 = b.atom_str("two").unwrap();
                    let fk1_dup = b.i64(1).unwrap();
                    let fv1_dup = b.atom_str("one").unwrap();
                    let flat = b
                        .map_from_pairs(&[(fk2, fv2), (fk1, fv1), (fk1_dup, fv1_dup)])
                        .unwrap();
                    let fk1_upd = b.i64(1).unwrap();
                    let fv1_upd = b.atom_str("updated").unwrap();
                    let flat = b.map_update(flat, fk1_upd, fv1_upd).unwrap();
                    let fk2_rem = b.i64(2).unwrap();
                    let flat = b.map_remove(flat, fk2_rem).unwrap();

                    let map_ref = args.get(0).unwrap();
                    assert!(map_ref.is_map());
                    assert_eq!(map_ref.map_len(), Some(45));

                    let v5 = map_ref
                        .try_map_get(call.term_ref(probe5))
                        .unwrap()
                        .expect("key_05 present");
                    assert_eq!(v5.as_i64(), Some(5555));

                    let v10 = map_ref
                        .try_map_get(call.term_ref(probe10))
                        .unwrap()
                        .expect("key_10 present");
                    assert_eq!(v10.as_i64(), Some(10_000));

                    assert!(
                        map_ref
                            .try_map_get(call.term_ref(probe44_old))
                            .unwrap()
                            .is_none()
                    );

                    let v44_new = map_ref
                        .try_map_get(call.term_ref(probe44_new))
                        .unwrap()
                        .expect("key_44_new present");
                    assert_eq!(v44_new.as_i64(), Some(4444));

                    let mut visited = 0usize;
                    let res = map_ref.try_for_each_map_entry(|_k, _v| {
                        visited += 1;
                        Ok::<_, ()>(true)
                    });
                    assert_eq!(res, Ok(Some(45)));
                    assert_eq!(visited, 45);

                    let flat_ref = call.term_ref(flat);
                    assert_eq!(flat_ref.map_len(), Some(1));
                    assert!(
                        flat_ref
                            .try_map_get(call.term_ref(fk1))
                            .unwrap()
                            .unwrap()
                            .is_atom_str("updated")
                    );
                    assert!(flat_ref.try_map_get(call.term_ref(fk2)).unwrap().is_none());
                },
            );
        })
        .unwrap();
}

#[test]
fn overflow_scratch_16_word_slab_and_5000_list_cursor_zero_leak() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();
    let base_bin = Binary::live_bytes();

    {
        let atoms = AtomTable::with_bootstrap();
        // Guardrail 3: tiny 16-word Young slab forces immediate `OverflowScratch` (`TAG_OVERFLOW`) spill.
        let mut owner = RegionOwner::with_capacity(16, 16);

        let (mut roots, ov) = owner
            .with_compat_frame(&atoms, ResourceTableRef::None, None, |call| {
                // First verify aborted `CompatYoungCursorWriter` rolls back cleanly!
                let mut aborted = call.begin_young_cursor();
                aborted.begin_list().unwrap();
                aborted.write_i64(111).unwrap();
                aborted.write_i64(222).unwrap();
                aborted.write_bytes(b"discarded_overflow_bytes").unwrap();
                drop(aborted);

                // Verify MAX_ATOM_CHARS > 255 hits `SystemLimit` explicitly.
                let long_atom = "a".repeat(256);
                assert_eq!(
                    call.intern_atom(&long_atom),
                    Err(CompatBuildErr::SystemLimit)
                );

                // Stream a 5,000-element list + nested tuple + big binary via `CompatYoungCursorWriter`
                // without any Rust stack recursion!
                let mut cur = call.begin_young_cursor();
                cur.begin_tuple().unwrap();
                cur.write_atom_str("stream_ok").unwrap();
                cur.begin_list().unwrap();
                for i in 0..5_000i64 {
                    cur.write_i64(i).unwrap();
                }
                cur.end_list().unwrap();
                cur.write_bytes(&[0xAB; 256]).unwrap();
                cur.end_tuple().unwrap();
                let root = cur.finish().unwrap().raw();

                // Verify live readback across `TAG_OVERFLOW` (`0b111`) inside the same call before GC!
                let root_ref = call.frame().term_ref(BifVal::from_raw_unchecked_call(root));
                assert_eq!(root_ref.raw().tag(), TAG_OVERFLOW);
                assert_eq!(root_ref.tuple_len(), Some(3));
                assert!(root_ref.tuple_element(0).unwrap().is_atom_str("stream_ok"));
                let list_ref = root_ref.tuple_element(1).unwrap();
                let sum = list_ref
                    .try_fold_list(0i64, |acc, elem| Ok::<_, ()>(acc + elem.as_i64().unwrap()))
                    .unwrap()
                    .unwrap();
                assert_eq!(sum, (0..5_000i64).sum::<i64>());
                let bin_ref = root_ref.tuple_element(2).unwrap();
                assert_eq!(bin_ref.as_aligned_bytes().unwrap().as_ref(), &[0xAB; 256]);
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
                let rv = BifVal::from_raw_unchecked_call(root_after_gc);
                with_compat_call(
                    ctx,
                    &atoms,
                    ResourceTableRef::None,
                    None,
                    500,
                    &[rv],
                    |_call, args| {
                        let root_ref = args.get(0).unwrap();
                        assert_eq!(root_ref.tuple_len(), Some(3));
                        let list_ref = root_ref.tuple_element(1).unwrap();
                        let (count, sum) = list_ref
                            .try_fold_list((0usize, 0i64), |(c, s), elem| {
                                Ok::<_, ()>((c + 1, s + elem.as_i64().unwrap()))
                            })
                            .unwrap()
                            .unwrap();
                        assert_eq!(count, 5_000);
                        assert_eq!(sum, 12_497_500);
                    },
                );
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
    // Run twice: first in generous 1024-word Young heap, second in cramped 16-word Young (`TAG_OVERFLOW`).
    for young_cap in [1024usize, 16usize] {
        let mut owner = RegionOwner::with_capacity(young_cap, 256);
        let (_out, _ov) = owner
            .with_compat_frame(&atoms, ResourceTableRef::None, None, |call| {
                let mut b = call.builder();

                // Ranks in strict OTP total order:
                // numbers < atoms < refs < funs < ports < pids < tuples < maps < nil < cons < bitstrings
                let big_neg = b.bigint_from_limbs(true, &[0x11, 0x22]).unwrap();
                let int_neg = b.i64(-10).unwrap();
                let flt_one = b.f64(1.0).unwrap();
                let int_one = b.i64(1).unwrap();
                let flt_one_half = b.f64(1.5).unwrap();
                let big_pos = b.u64((SMALL_MAX as u64) + 50).unwrap();
                let atom_aaa = b.atom_str("aaa").unwrap();
                let atom_zzz = b.atom_str("zzz").unwrap();
                let r1 = b.local_ref(1).unwrap();
                let f1 = b.external_fun("aaa", "zzz", 2).unwrap();
                let port1 = b.port(4, 0).unwrap();
                let pid1 = b.pid(7, 0).unwrap();
                let t_empty = b.tuple(&[]).unwrap();
                let t1_a = b.i64(1).unwrap();
                let t1_b = b.atom_str("a").unwrap();
                let t_two = b.tuple(&[t1_a, t1_b]).unwrap();
                let m_empty = b.map_from_pairs(&[]).unwrap();
                let mk1 = b.i64(1).unwrap();
                let mv1 = b.i64(2).unwrap();
                let m_one = b.map_from_pairs(&[(mk1, mv1)]).unwrap();
                let nil_v = b.nil().unwrap();
                let ch1 = b.i64(1).unwrap();
                let cn1 = b.nil().unwrap();
                let cons_proper = b.cons(ch1, cn1).unwrap();
                let imp_h = b.i64(1).unwrap();
                let imp_t = b.i64(2).unwrap();
                let cons_improper = b.cons(imp_h, imp_t).unwrap();
                let bin_empty = b.bytes(&[]).unwrap();
                let bin_abc = b.bytes(b"abc").unwrap();
                let bs_sub = b.bitstring(&[0b1010_0000], 3).unwrap();

                // Verify `1 == 1.0` (`erl_eq_arith`) vs `1 =/= 1.0` (`erl_eq_exact`) and `erl_cmp(1, 1.0) == Equal`.
                let r_int1 = call.term_ref(int_one);
                let r_flt1 = call.term_ref(flt_one);
                assert!(r_int1.erl_eq_arith(r_flt1));
                assert!(!r_int1.erl_eq_exact(r_flt1));
                assert_eq!(r_int1.erl_cmp(r_flt1), Ordering::Equal);
                assert_eq!(r_int1.erl_cmp_exact(r_flt1), Ordering::Less);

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
                    let ti = call.term_ref(ordered[i]);
                    assert_eq!(ti.erl_cmp(ti), Ordering::Equal);
                    assert!(ti.erl_eq_exact(ti));
                    for item in &ordered[(i + 1)..] {
                        let tj = call.term_ref(*item);
                        assert_eq!(
                            ti.erl_cmp(tj),
                            Ordering::Less,
                            "rank order failed at young_cap={young_cap} idx={i}"
                        );
                        assert_eq!(tj.erl_cmp(ti), Ordering::Greater);
                        assert!(!ti.erl_eq_exact(tj));
                    }
                }

                // Differential OTP 29 check on ordering + `erlang:phash2/1` and `erlang:phash2/2`:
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
                let dream_hashes: Vec<u32> = dream_terms
                    .iter()
                    .map(|t| call.term_ref(*t).phash2().unwrap())
                    .collect();
                let dream_rhashes: Vec<u32> = dream_terms
                    .iter()
                    .map(|t| call.term_ref(*t).phash2_with_range(1024).unwrap())
                    .collect();
                assert_eq!(dream_hashes, otp_hashes, "phash2/1 mismatch at young_cap={young_cap}");
                assert_eq!(dream_rhashes, otp_rhashes, "phash2/2 mismatch at young_cap={young_cap}");
            })
            .unwrap();
    }
}

#[test]
fn process_bif_host_and_uniform_core_bif_dispatch() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();
    let reg_atom = atoms.intern("my_worker");
    let mod_atom = atoms.intern("lists");
    let fun_atom = atoms.intern("reverse");
    let pid = RawWord::pid(42, 0);
    let gl_pid = RawWord::pid(1, 0);

    let mut host = StandaloneCompatProcessHost::new(pid);
    host.group_leader = Some(gl_pid);
    host.local_node_atom = atoms.intern("dream@localhost");
    host.registered.insert(reg_atom, pid);
    host.exports.push((mod_atom, fun_atom, 1));
    host.loader_file_source = Some(CompatLoaderFileSource(Box::new(String::from(
        "in_memory_beam",
    ))));

    fn v1_proc_query<'c>(
        self_pid: RawWord,
        call: &mut CompatNativeCall<'c>,
        args: CompatBifArgs<'c>,
        proc_ctx: &mut CompatProcessCtx<'_>,
    ) -> CompatOutcome<'c> {
        let name = args.with_term_ref(0, |t| t.as_atom_id()).unwrap().unwrap();
        assert_eq!(proc_ctx.current_pid(), Some(self_pid));
        assert!(proc_ctx.is_local_pid(self_pid));
        assert!(proc_ctx.is_local_node_atom(proc_ctx.local_node_atom()));
        assert_eq!(proc_ctx.whereis_name(name), Some(self_pid));
        assert!(proc_ctx.current_group_leader().is_some());
        assert_eq!(proc_ctx.registered_names().len(), 1);
        assert_eq!(proc_ctx.live_pids(), vec![self_pid]);
        assert!(proc_ctx.take_loader_file_source().is_some());
        assert!(proc_ctx.take_loader_file_source().is_none());

        let mref = proc_ctx.mint_reference(call);
        let found_pid = call.build(|b| b.pid(42, 0)).unwrap();
        let tup = call.build(|b| b.tuple(&[mref, found_pid])).unwrap();
        call.return_term(tup)
    }

    fn v1_proc_apply<'c>(
        _self_pid: RawWord,
        call: &mut CompatNativeCall<'c>,
        args: CompatBifArgs<'c>,
        proc_ctx: &mut CompatProcessCtx<'_>,
    ) -> CompatOutcome<'c> {
        let mode = args.with_term_ref(0, |t| t.as_i64()).unwrap().unwrap();
        let resume: dreamvm_core_bif::compat_v1_shim::CompatApplyResume =
            Box::new(|_ctx, res| match res {
                Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(w)),
                Err(_) => BifRet::err(BifErr::BadArg),
            });
        if mode == 1 {
            let m = call.intern_atom("lists").unwrap();
            let f = call.intern_atom("reverse").unwrap();
            assert!(proc_ctx.is_exported(m, f, 1));
            proc_ctx.apply_mfa(call, m, f, vec![RawWord::nil()], resume)
        } else {
            let fun_word = call
                .build(|b| b.external_fun("lists", "reverse", 1))
                .unwrap()
                .raw();
            proc_ctx.apply_fun(call, fun_word, vec![RawWord::small(7)], resume)
        }
    }

    fn v1_stateless_double<'c>(
        call: &mut CompatNativeCall<'c>,
        args: CompatBifArgs<'c>,
    ) -> CompatOutcome<'c> {
        match args.with_term_ref(0, |t| t.as_i64()) {
            Ok(Some(v)) => call.return_i64(v * 2),
            _ => call.badarg(),
        }
    }

    let mut owner = RegionOwner::with_capacity(256, 256);
    owner
        .with_bif_ctx(|ctx| {
            let ets = EtsRegistry::new();
            let mut env = CoreBifEnv {
                ctx,
                atoms: &atoms,
                self_pid: pid,
                ets: &ets,
                bad_culprit: RawWord::nil(),
            };

            let ret_proc = dispatch_v1_as_core_bif(
                &mut env,
                &[BifVal::atom(reg_atom)],
                CompatV1BifKind::Process(v1_proc_query),
                Some(&mut host),
            );
            assert!(!ret_proc.is_err());

            let ret_stateless = dispatch_v1_as_core_bif(
                &mut env,
                &[BifVal::small(21)],
                CompatV1BifKind::Stateless(v1_stateless_double),
                None,
            );
            assert_eq!(ret_stateless.into_result(), Ok(BifVal::small(42)));

            let ret_mfa = dispatch_v1_as_core_bif(
                &mut env,
                &[BifVal::small(1)],
                CompatV1BifKind::Process(v1_proc_apply),
                Some(&mut host),
            );
            assert!(ret_mfa.is_err());
            assert_eq!(ret_mfa, CompatOutcome::cold().into_bif_ret());
            match *take_pending_cold_outcome().expect("TrapApply stored") {
                BifColdOutcome::TrapApply(trap) => {
                    assert!(matches!(
                        trap.target,
                        dreamvm_core_bif::compat_v1_shim::CompatApplyTarget::Mfa { .. }
                    ));
                    assert_eq!(trap.arguments, vec![RawWord::nil()]);
                }
                other => panic!("expected TrapApply, got {other:?}"),
            }

            let ret_fun = dispatch_v1_as_core_bif(
                &mut env,
                &[BifVal::small(2)],
                CompatV1BifKind::Process(v1_proc_apply),
                Some(&mut host),
            );
            assert!(ret_fun.is_err());
            match *take_pending_cold_outcome().expect("TrapApply fun stored") {
                BifColdOutcome::TrapApply(trap) => {
                    assert!(matches!(
                        trap.target,
                        dreamvm_core_bif::compat_v1_shim::CompatApplyTarget::Fun(_)
                    ));
                    assert_eq!(trap.arguments, vec![RawWord::small(7)]);
                }
                other => panic!("expected TrapApply Fun, got {other:?}"),
            }
        })
        .unwrap();

    // Also inspect that `CoreBifFn` uniform wrapper compiles cleanly as a function pointer.
    fn core_shim_entry<'ctx, 'call, 'vm>(
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        fn inc<'c>(call: &mut CompatNativeCall<'c>, args: CompatBifArgs<'c>) -> CompatOutcome<'c> {
            match args.with_term_ref(0, |t| t.as_i64()) {
                Ok(Some(v)) => call.return_i64(v + 1),
                _ => call.badarg(),
            }
        }
        dispatch_v1_as_core_bif(env, args, CompatV1BifKind::Stateless(inc), None)
    }
    let _fp: CoreBifFn = core_shim_entry;
}

#[test]
fn rehome_and_cross_frame_dag_copy_with_drop_cleanup() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct DropCounter(Arc<AtomicBool>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.store(true, AtomicOrd::SeqCst);
        }
    }

    let atoms = AtomTable::with_bootstrap();
    let dropped_flag = Arc::new(AtomicBool::new(false));
    {
        let mut resources = ColdResourceTable::new();
        let mut src_owner = RegionOwner::with_capacity(256, 256);
        let mut dst_owner = RegionOwner::with_capacity(256, 256);

        let flag_clone = Arc::clone(&dropped_flag);
        let (dag_raw, _ov_src) = src_owner
            .with_compat_frame(&atoms, ResourceTableRef::BorrowedMut(&mut resources), None, |src_call| {
                let (res_handle, big_v, bin_v, map_v) = {
                    let mut b = src_call.builder();
                    let r = b
                        .resource_with_dtor(DropCounter(flag_clone), |_payload| {})
                        .unwrap();
                    let big = b.bigint_from_limbs(false, &[9, 8]).unwrap();
                    let bin = b.bytes(b"cross_frame_payload_with_enough_bytes_for_refc_bin_threshold_0123456789abcdef").unwrap();
                    let k = b.atom_str("rehome_key").unwrap();
                    let v = b.i64(999).unwrap();
                    let m = b.map_from_pairs(&[(k, v)]).unwrap();
                    (r, big, bin, m)
                };
                let dag = src_call.build(|b| b.tuple(&[res_handle, big_v, bin_v, map_v])).unwrap();

                // Same-frame rehome is zero-copy identical word.
                let src_frame = src_call.frame();
                let same = src_call
                    .build(|b| b.rehome(src_frame.term_ref(BifVal::from_raw_unchecked_call(dag.raw()))))
                    .unwrap();
                assert_eq!(same.raw(), dag.raw());
                dag.raw()
            })
            .unwrap();

        // Cross-frame rehome deep-copies the DAG (including Overflow/Heap objects) into `dst_owner`!
        src_owner
            .with_compat_frame(
                &atoms,
                ResourceTableRef::Borrowed(&resources),
                None,
                |src_call| {
                    let src_frame = src_call.frame();
                    let src_dag_ref = src_frame.term_ref(BifVal::from_raw_unchecked_call(dag_raw));
                    dst_owner
                        .with_compat_frame(
                            &atoms,
                            ResourceTableRef::Borrowed(&resources),
                            None,
                            |dst_call| {
                                let copied = dst_call.build(|b| b.rehome(src_dag_ref)).unwrap();
                                let dst_frame = dst_call.frame();
                                let r = dst_frame
                                    .term_ref(BifVal::from_raw_unchecked_call(copied.raw()));
                                assert_eq!(r.tuple_len(), Some(4));
                                assert!(
                                    r.tuple_element(0)
                                        .unwrap()
                                        .get_resource::<DropCounter>()
                                        .is_some()
                                );
                                assert_eq!(
                                    r.tuple_element(1).unwrap().as_integer_sign_magnitude(),
                                    Some((false, vec![9, 8]))
                                );
                                assert!(
                                    r.tuple_element(2)
                                        .unwrap()
                                        .as_aligned_bytes()
                                        .unwrap()
                                        .starts_with(b"cross_frame_payload")
                                );
                                let m_elem = r.tuple_element(3).unwrap();
                                let mk = dst_call.build(|b| b.atom_str("rehome_key")).unwrap();
                                assert_eq!(
                                    m_elem
                                        .try_map_get(
                                            dst_frame.term_ref(BifVal::from_raw_unchecked_call(
                                                mk.raw()
                                            ))
                                        )
                                        .unwrap()
                                        .unwrap()
                                        .as_i64(),
                                    Some(999)
                                );
                            },
                        )
                        .unwrap();
                },
            )
            .unwrap();
        assert!(!dropped_flag.load(AtomicOrd::SeqCst));
    }
    assert!(
        dropped_flag.load(AtomicOrd::SeqCst),
        "ColdResourceTable drop must invoke destructor"
    );
}

#[test]
fn otp29_referenced_byte_size_match_ctx_i61_boundaries_cross_frame_and_keepguard() {
    let _guard = ORIGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let atoms = AtomTable::with_bootstrap();

    // 1. Differential compiled-BEAM OTP 29 check on `binary:referenced_byte_size/1` for inline
    //    HeapBin slices (`S16`), partial bitstrings (`<<Five:3>>`), and RefcBin slices (`RS65`)!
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
            // Allocate an inline 6B HeapBin and a 128B RefcBin, then start and advance `HDR_MATCH_CTX` on both!
            let inline_bin = dreamvm_core_heap::binary::alloc_binary_raw(&mut ctx.heap, b"hello!");
            let mctx_inline = bs_start_match_raw(&mut ctx.heap, inline_bin).unwrap();
            let _ = bs_get_u16_be_raw(&mut ctx.heap, mctx_inline).unwrap(); // remaining 4 bytes ("llo!")

            let refc_bin = dreamvm_core_heap::binary::alloc_binary_raw(&mut ctx.heap, &[0xAB; 128]);
            let mctx_refc = bs_start_match_raw(&mut ctx.heap, refc_bin).unwrap();
            let _ = bs_get_u16_be_raw(&mut ctx.heap, mctx_refc).unwrap(); // remaining 126 bytes

            with_compat_call(
                ctx,
                &atoms,
                ResourceTableRef::None,
                None,
                1000,
                &[
                    BifVal::from_raw_unchecked_call(mctx_inline),
                    BifVal::from_raw_unchecked_call(mctx_refc),
                    BifVal::from_raw_unchecked_call(refc_bin),
                ],
                |call, args| {
                    let mc_in = args.get(0).unwrap();
                    assert!(mc_in.is_binary());
                    assert!(mc_in.is_bitstring());
                    assert_eq!(mc_in.bit_size(), Some(32));
                    assert_eq!(mc_in.referenced_byte_size(), Some(4));
                    assert_eq!(mc_in.as_aligned_bytes().unwrap().as_ref(), b"llo!");
                    assert_eq!(mc_in.copy_aligned_bitstring_bytes().unwrap(), b"llo!");

                    let (llo_bin, bs_masked, bs_clean, refc_sub) = {
                        let mut b = call.builder();
                        let llo_bin = b.bytes(b"llo!").unwrap();
                        let bs_masked = b.bitstring(&[0b1011_1111], 3).unwrap();
                        let bs_clean = b.bitstring(&[0b1010_0000], 3).unwrap();
                        let refc_built = CompatBuilt::from_bif_val(args.raw_arg(2).unwrap());
                        let refc_sub = b.sub_bitstring(refc_built, 16, 32).unwrap();
                        (llo_bin, bs_masked, bs_clean, refc_sub)
                    };

                    // Unmasked trailing bits in `bitstring` are masked before `alloc_binary_raw`.
                    assert_eq!(
                        call.term_ref(bs_masked).phash2(),
                        call.term_ref(bs_clean).phash2()
                    );
                    assert!(
                        call.term_ref(bs_masked)
                            .erl_eq_exact(call.term_ref(bs_clean))
                    );
                    assert_eq!(mc_in.phash2(), call.term_ref(llo_bin).phash2());

                    // SubBin and MatchCtx over 128B RefcBin both report `referenced_byte_size == 128`
                    // and borrow `&'call [u8]` with zero byte copies!
                    let refc_sub_ref = call.term_ref(refc_sub);
                    assert_eq!(refc_sub_ref.referenced_byte_size(), Some(128));
                    assert!(matches!(
                        refc_sub_ref.as_aligned_bytes().unwrap(),
                        std::borrow::Cow::Borrowed(s) if s == [0xAB; 4]
                    ));

                    let mc_rf = args.get(1).unwrap();
                    assert!(mc_rf.is_binary());
                    assert_eq!(mc_rf.bit_size(), Some(126 * 8));
                    assert_eq!(mc_rf.referenced_byte_size(), Some(128));
                    assert!(matches!(
                        mc_rf.as_aligned_bytes().unwrap(),
                        std::borrow::Cow::Borrowed(s) if s.len() == 126 && s[0] == 0xAB
                    ));

                    // 2. Asymmetric `i61` Small vs Boxed `HDR_BIG_INT` boundary (`-(1<<60)` vs `+(1<<60)`):
                    let (min_small, min_minus_1, max_small, plus_2p60, i64_min, i64_max, u64_max) = {
                        let mut b = call.builder();
                        let min_small = b.i64(SMALL_MIN).unwrap(); // -(1 << 60) -> TAG_SMALL
                        let min_minus_1 = b.i64(SMALL_MIN - 1).unwrap(); // -(1 << 60) - 1 -> TAG_BOXED
                        let max_small = b.i64(SMALL_MAX).unwrap(); // (1 << 60) - 1 -> TAG_SMALL
                        let plus_2p60 = b.i64(1i64 << 60).unwrap(); // +(1 << 60) -> TAG_BOXED!
                        let i64_min = b.i64(i64::MIN).unwrap();
                        let i64_max = b.i64(i64::MAX).unwrap();
                        let u64_max = b.u64(u64::MAX).unwrap();
                        (
                            min_small,
                            min_minus_1,
                            max_small,
                            plus_2p60,
                            i64_min,
                            i64_max,
                            u64_max,
                        )
                    };

                    assert_eq!(min_small.raw().tag(), TAG_SMALL);
                    assert_eq!(max_small.raw().tag(), TAG_SMALL);
                    assert_eq!(min_minus_1.raw().tag(), TAG_BOXED);
                    assert_eq!(plus_2p60.raw().tag(), TAG_BOXED);
                    assert_eq!(call.term_ref(min_small).as_i64(), Some(SMALL_MIN));
                    assert_eq!(call.term_ref(min_minus_1).as_i64(), Some(SMALL_MIN - 1));
                    assert_eq!(call.term_ref(plus_2p60).as_i64(), Some(1i64 << 60));
                    assert_eq!(call.term_ref(plus_2p60).as_u64(), Some(1u64 << 60));
                    assert_eq!(call.term_ref(i64_min).as_i64(), Some(i64::MIN));
                    assert_eq!(call.term_ref(i64_max).as_i64(), Some(i64::MAX));
                    assert_eq!(call.term_ref(u64_max).as_u64(), Some(u64::MAX));
                    assert_eq!(call.term_ref(u64_max).as_i64(), None);

                    // 3. `visit_flat_map_exact_entries` visits out-of-order interned atoms in exact BEAM order!
                    let fmap = {
                        let mut b = call.builder();
                        let z_atom = b.atom_str("zzz_out_of_order").unwrap();
                        let a_atom = b.atom_str("aaa_out_of_order").unwrap();
                        assert!(z_atom.raw().as_atom().unwrap() < a_atom.raw().as_atom().unwrap());
                        let v1 = b.i64(1).unwrap();
                        let v2 = b.i64(2).unwrap();
                        b.map_from_pairs(&[(z_atom, v2), (a_atom, v1)]).unwrap()
                    };
                    let mut visited_names = Vec::new();
                    let count = call
                        .term_ref(fmap)
                        .visit_flat_map_exact_entries(|k, v| {
                            visited_names.push((k.as_atom_str().unwrap(), v.as_i64().unwrap()));
                            Ok::<_, ()>(true)
                        })
                        .unwrap()
                        .unwrap();
                    assert_eq!(count, 2);
                    assert_eq!(
                        visited_names,
                        vec![
                            ("aaa_out_of_order".to_owned(), 1),
                            ("zzz_out_of_order".to_owned(), 2),
                        ]
                    );
                },
            );
        })
        .unwrap();

    // 4. Cross-frame `erl_cmp`, `erl_cmp_exact`, `erl_eq_exact`, `erl_eq_arith`, and `try_map_get`
    //    across two distinct heaps AND two distinct `AtomTable`s (proving zero wrong-heap aliasing!).
    let atoms_a = AtomTable::with_bootstrap();
    let atoms_b = AtomTable::with_bootstrap();
    // Intern in opposite orders on `atoms_a` vs `atoms_b` so raw atom IDs collide on different names!
    let _ = atoms_a.intern("alpha_only_first_in_a");
    let _ = atoms_a.intern("shared_cross_atom");
    let _ = atoms_b.intern("shared_cross_atom");
    let _ = atoms_b.intern("alpha_only_first_in_a");

    let mut owner_a = RegionOwner::with_capacity(256, 64);
    let mut owner_b = RegionOwner::with_capacity(256, 64);
    owner_a
        .with_compat_frame(&atoms_a, ResourceTableRef::None, None, |call_a| {
            let (tup_a, int_one_a, map_a) = {
                let mut ba = call_a.builder();
                // At young offset 0 in `owner_a`: `{<<"same_key">>, shared_cross_atom}`
                let ka_bin = ba.bytes(b"same_key").unwrap();
                let ka_atom = ba.atom_str("shared_cross_atom").unwrap();
                let key_a = ba.tuple(&[ka_bin, ka_atom]).unwrap();
                let val_a = ba.i64(777).unwrap();
                let map = ba.map_from_pairs(&[(key_a, val_a)]).unwrap();
                let one = ba.i64(1).unwrap();
                (key_a, one, map)
            };
            let ref_tup_a = call_a.term_ref(tup_a);
            let ref_one_a = call_a.term_ref(int_one_a);
            let ref_map_a = call_a.term_ref(map_a);

            owner_b
                .with_compat_frame(&atoms_b, ResourceTableRef::None, None, |call_b| {
                    let (dummy_at_zero_b, tup_b_eq, tup_b_gt, flt_one_b) = {
                        let mut bb = call_b.builder();
                        // Put a completely different tuple `{999999, 888888}` at offset 0 in `owner_b`
                        // so any wrong-heap dereference would compare against `{999999, 888888}`!
                        let n1 = bb.i64(999_999).unwrap();
                        let n2 = bb.i64(888_888).unwrap();
                        let dummy = bb.tuple(&[n1, n2]).unwrap();

                        let kb_bin = bb.bytes(b"same_key").unwrap();
                        let kb_atom = bb.atom_str("shared_cross_atom").unwrap();
                        let key_b = bb.tuple(&[kb_bin, kb_atom]).unwrap();

                        let gt_bin = bb.bytes(b"zzzz_key").unwrap();
                        let key_gt = bb.tuple(&[gt_bin, kb_atom]).unwrap();
                        let flt_one = bb.f64(1.0).unwrap();
                        (dummy, key_b, key_gt, flt_one)
                    };
                    let ref_dummy_b = call_b.term_ref(dummy_at_zero_b);
                    let ref_tup_b_eq = call_b.term_ref(tup_b_eq);
                    let ref_tup_b_gt = call_b.term_ref(tup_b_gt);
                    let ref_flt_one_b = call_b.term_ref(flt_one_b);

                    assert!(!ref_tup_a.same_tagged_word(ref_tup_b_eq));
                    assert!(!ref_tup_a.erl_eq_exact(ref_dummy_b));
                    assert!(ref_tup_a.erl_eq_exact(ref_tup_b_eq));
                    assert_eq!(ref_tup_a.erl_cmp(ref_tup_b_eq), Ordering::Equal);
                    assert_eq!(ref_tup_a.erl_cmp_exact(ref_tup_b_eq), Ordering::Equal);
                    assert_eq!(ref_tup_a.erl_cmp(ref_tup_b_gt), Ordering::Less);
                    assert!(ref_one_a.erl_eq_arith(ref_flt_one_b));
                    assert!(!ref_one_a.erl_eq_exact(ref_flt_one_b));
                    assert_eq!(ref_one_a.erl_cmp(ref_flt_one_b), Ordering::Equal);
                    assert_eq!(ref_one_a.erl_cmp_exact(ref_flt_one_b), Ordering::Less);

                    // Cross-frame boxed key lookup into `ref_map_a`!
                    let found = ref_map_a
                        .try_map_get(ref_tup_b_eq)
                        .unwrap()
                        .expect("cross-frame key found");
                    assert_eq!(found.as_i64(), Some(777));
                    assert!(ref_map_a.try_map_get(ref_tup_b_gt).unwrap().is_none());
                })
                .unwrap();
        })
        .unwrap();

    // 5. `ColdResourceTable` `KeepGuard` preservation (`existing_resource` + `rehome` deferring `dtor`
    //    when table slot is retired mid-flight) AND `MagicRef` over `SharedColdResourceTable`!
    let dtor_ran = Arc::new(AtomicBool::new(false));
    let shared_tbl = SharedColdResourceTable::new();
    let mut src_res_owner = RegionOwner::with_capacity(128, 64);
    let mut dst_res_owner = RegionOwner::with_capacity(128, 64);

    src_res_owner
        .with_compat_frame(
            &atoms,
            ResourceTableRef::Shared(&shared_tbl),
            None,
            |src_call| {
                let dtor_flag = Arc::clone(&dtor_ran);
                let (h1, h2, handle_id, magic_term) = {
                    let mut b = src_call.builder();
                    let (first, res_arc) = b
                        .resource_arc(
                            Arc::new(4242u64),
                            Some(Box::new(move |_| {
                                dtor_flag.store(true, AtomicOrd::SeqCst);
                            })),
                        )
                        .unwrap();
                    let id = res_arc.handle().expect("allocated handle id");
                    // Re-embed via `existing_resource`, then drop local `res_arc` so ONLY the frame's
                    // `kept_handles` holds the `KeepGuard`!
                    let second = b.existing_resource(&res_arc).unwrap();
                    drop(res_arc);

                    let m = b
                        .magic_ref(MagicRefPayload::Custom {
                            kind_tag: 77,
                            data: Arc::new("shared_magic_ok".to_owned()),
                        })
                        .unwrap();
                    (first, second, id, m)
                };

                let r1 = src_call.term_ref(h1);
                let r2 = src_call.term_ref(h2);
                assert!(
                    r1.erl_eq_exact(r2),
                    "existing_resource preserves `=:=` handle identity"
                );

                // `get_magic` succeeds on `ResourceTableRef::Shared`!
                let m_ref = src_call.term_ref(magic_term);
                assert!(matches!(
                    m_ref.get_magic(),
                    Some(MagicRefPayload::Custom { kind_tag: 77, .. })
                ));

                // Retire the resource slot in `shared_tbl` AND drain finalizers while `src_call` is live!
                assert!(shared_tbl.retire_handle(handle_id));
                shared_tbl.drain_finalizers();
                assert!(
                    !dtor_ran.load(AtomicOrd::SeqCst),
                    "KeepGuard in CompatCallFrame must defer destructor while frame is live!"
                );
                assert_eq!(r2.with_resource::<u64, _>(|v| *v), Some(4242));

                // Rehome `[h2, magic_term]` into `dst_res_owner` (`ResourceTableRef::None`) and verify
                // both `get_resource` and `get_magic` remain live via transferred custody!
                let pair = src_call.build(|b| b.tuple(&[h2, magic_term])).unwrap();
                let pair_ref = src_call.term_ref(pair);
                dst_res_owner
                    .with_compat_frame(&atoms, ResourceTableRef::None, None, |dst_call| {
                        let copied = dst_call.build(|b| b.rehome(pair_ref)).unwrap();
                        let cr = dst_call.term_ref(copied);
                        assert_eq!(
                            cr.tuple_element(0).unwrap().with_resource::<u64, _>(|v| *v),
                            Some(4242)
                        );
                        assert!(matches!(
                            cr.tuple_element(1).unwrap().get_magic(),
                            Some(MagicRefPayload::Custom { kind_tag: 77, .. })
                        ));
                    })
                    .unwrap();
            },
        )
        .unwrap();

    // Now that both `src_call` and `dst_call` frames have dropped, draining finalizers runs the dtor!
    shared_tbl.drain_finalizers();
    assert!(
        dtor_ran.load(AtomicOrd::SeqCst),
        "destructor must fire once all CompatCallFrames holding KeepGuard drop"
    );
}
