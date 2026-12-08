#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use core::cmp::Ordering;
use core::mem::size_of;
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrd};
use std::sync::{Arc, Mutex};

use dreamvm_core_bif::nif_rustler_bridge::{
    Decoder, Encoder, Env, ErlOption, ListIterator, MAX_NIF_BINARY_BYTES, MapIterator, NewBinary,
    NifAtom, NifBinary, NifBitstring, NifError, NifResult, NifTerm, OwnedEnv, OwnedNifBinary,
    RegionOwnerNifExt, ResourceTableRef, TermType, Truthy, invoke_rustler_nif,
    invoke_rustler_nif_with_exception, is_immediate_word, nif_add_i64_probe, with_nif_env,
};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal, RegionOwnerBifExt};
use dreamvm_core_heap::binary::offheap_buffer_ptr;
use dreamvm_core_heap::cold_resources::{ResourceArc, SharedColdResourceTable};
use dreamvm_core_heap::{AllocCategory, Binary, Processes, RegionOwner};
use dreamvm_core_word::{
    ATOM_OK, AtomTable, RawWord, SMALL_MAX, SMALL_MIN, SPACE_DETACHED, TAG_BOXED, TAG_CONS,
    TAG_OVERFLOW, TAG_SMALL, TAG_TUPLE,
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
        .stdin(std::process::Stdio::null())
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

#[test]
fn size_abi_immediate_mask_and_invoke_rustler_nif_errors() {
    assert_eq!(size_of::<Env<'static>>(), 8);
    assert_eq!(size_of::<NifTerm<'static>>(), 16);
    assert_eq!(size_of::<BifRet<'static>>(), 8);

    // Guardrail 2: `TAG_OVERFLOW` (`0b111`) is NOT immediate!
    assert!(is_immediate_word(RawWord::small(0)));
    assert!(is_immediate_word(RawWord::small(-42)));
    assert!(is_immediate_word(RawWord::atom(ATOM_OK)));
    assert!(is_immediate_word(RawWord::nil()));
    assert!(is_immediate_word(RawWord::EMPTY_TUPLE));
    assert!(!is_immediate_word(RawWord::overflow_ref(TAG_BOXED, 0)));
    assert!(!is_immediate_word(RawWord::overflow_ref(TAG_CONS, 2)));
    assert!(!is_immediate_word(RawWord::overflow_ref(TAG_TUPLE, 4)));

    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(64, 64);

    // Probe: valid i64 sum
    let (ret_ok, ov) = owner
        .with_bif_ctx(|ctx| {
            let args = [BifVal::small(BIF_RAW, 19), BifVal::small(BIF_RAW, 23)];
            nif_add_i64_probe(ctx, &args)
                .into_result()
                .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
        })
        .unwrap();
    assert!(ov.is_none());
    assert_eq!(ret_ok.unwrap().as_small(), Some(42));

    // Probe: overflow i64 -> BadArg
    let (ret_ovf, _) = owner
        .with_bif_ctx(|ctx| {
            let max_raw = dreamvm_core_heap::bigint::from_i64(&mut ctx.heap, i64::MAX);
            let max_w = ctx.brand_raw(max_raw);
            let args = [max_w, BifVal::small(BIF_RAW, 1)];
            nif_add_i64_probe(ctx, &args)
                .into_result()
                .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
        })
        .unwrap();
    assert_eq!(ret_ovf, Err(BifErr::BadArg));

    // All `NifError` variants + `badarg_marked` + callback-body panic isolation!
    fn nif_atom_ret<'a>(_env: Env<'a>, _args: &[NifTerm<'a>]) -> NifResult<NifTerm<'a>> {
        Err(NifError::Atom("not_found"))
    }
    fn nif_term_ret<'a>(_env: Env<'a>, _args: &[NifTerm<'a>]) -> NifResult<NifTerm<'a>> {
        Err(NifError::Term(Box::new("oops")))
    }
    fn nif_raise_atom<'a>(_env: Env<'a>, _args: &[NifTerm<'a>]) -> NifResult<NifTerm<'a>> {
        Err(NifError::RaiseAtom("badmap"))
    }
    fn nif_raise_term<'a>(_env: Env<'a>, _args: &[NifTerm<'a>]) -> NifResult<NifTerm<'a>> {
        Err(NifError::RaiseTerm(Box::new((123i64, "boom"))))
    }
    fn nif_badarg_ret<'a>(_env: Env<'a>, _args: &[NifTerm<'a>]) -> NifResult<NifTerm<'a>> {
        Err(NifError::BadArg)
    }
    fn nif_badarg_sticky<'a>(env: Env<'a>, _args: &[NifTerm<'a>]) -> NifResult<NifTerm<'a>> {
        let t = env.make_badarg_term();
        Ok(t)
    }
    fn nif_panics<'a>(_env: Env<'a>, _args: &[NifTerm<'a>]) -> NifResult<NifTerm<'a>> {
        panic!("intentional test panic");
    }

    let mut raised = None;
    let (r_atom, _) = owner
        .with_bif_ctx(|ctx| {
            invoke_rustler_nif(ctx, &atoms, ResourceTableRef::None, &[], nif_atom_ret)
                .into_result()
                .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
        })
        .unwrap();
    assert_eq!(r_atom.unwrap().as_atom(), Some(atoms.intern("not_found")));

    let (r_badarg, _) = owner
        .with_bif_ctx(|ctx| {
            invoke_rustler_nif(ctx, &atoms, ResourceTableRef::None, &[], nif_badarg_ret)
                .into_result()
                .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
        })
        .unwrap();
    assert_eq!(r_badarg, Err(BifErr::BadArg));

    let (r_term, _) = owner
        .with_bif_ctx(|ctx| {
            invoke_rustler_nif(ctx, &atoms, ResourceTableRef::None, &[], nif_term_ret)
                .into_result()
                .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
        })
        .unwrap();
    let err_tup_raw = r_term.unwrap();
    owner
        .with_bif_ctx(|ctx| {
            with_nif_env(ctx, &atoms, ResourceTableRef::None, None, |env| {
                let decoded: Result<String, String> = env.brand_raw(err_tup_raw).decode().unwrap();
                assert_eq!(decoded, Err("oops".to_owned()));
            });
        })
        .unwrap();

    let (r_raise_atom, _) = owner
        .with_bif_ctx(|ctx| {
            invoke_rustler_nif_with_exception(
                ctx,
                &atoms,
                ResourceTableRef::None,
                None,
                &[],
                &mut raised,
                nif_raise_atom,
            )
            .into_result()
            .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
        })
        .unwrap();
    assert_eq!(r_raise_atom, Err(BifErr::BadMap));
    assert_eq!(raised, Some(RawWord::atom(atoms.intern("badmap"))));

    let (r_raise_term, _) = owner
        .with_bif_ctx(|ctx| {
            invoke_rustler_nif_with_exception(
                ctx,
                &atoms,
                ResourceTableRef::None,
                None,
                &[],
                &mut raised,
                nif_raise_term,
            )
            .into_result()
            .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
        })
        .unwrap();
    assert_eq!(r_raise_term, Err(BifErr::BadArg));
    let raised_raw = raised.unwrap();
    owner
        .with_bif_ctx(|ctx| {
            with_nif_env(ctx, &atoms, ResourceTableRef::None, None, |env| {
                let decoded: (i64, String) = env.brand_raw(raised_raw).decode().unwrap();
                assert_eq!(decoded, (123, "boom".to_owned()));
            });
        })
        .unwrap();

    let (r_sticky, _) = owner
        .with_bif_ctx(|ctx| {
            invoke_rustler_nif(ctx, &atoms, ResourceTableRef::None, &[], nif_badarg_sticky)
                .into_result()
                .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
        })
        .unwrap();
    assert_eq!(r_sticky, Err(BifErr::BadArg));

    let (r_panic, _) = owner
        .with_bif_ctx(|ctx| {
            invoke_rustler_nif_with_exception(
                ctx,
                &atoms,
                ResourceTableRef::None,
                None,
                &[],
                &mut raised,
                nif_panics,
            )
            .into_result()
            .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
        })
        .unwrap();
    assert_eq!(r_panic, Err(BifErr::BadArg));
    assert_eq!(raised, Some(RawWord::atom(atoms.intern("nif_panicked"))));
}

#[test]
fn in_env_cross_arena_panics() {
    let atoms = AtomTable::with_bootstrap();
    let mut o1 = RegionOwner::with_capacity(32, 32);
    let mut o2 = RegionOwner::with_capacity(32, 32);
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        o1.with_bif_ctx(|c1| {
            with_nif_env(c1, &atoms, ResourceTableRef::None, None, |e1| {
                let t1 = 7i64.encode(e1);
                o2.with_bif_ctx(|c2| {
                    with_nif_env(c2, &atoms, ResourceTableRef::None, None, |e2| {
                        let _ = t1.in_env(e2);
                    });
                });
            });
        });
    }));
    let err = res.expect_err("cross-arena in_env must panic");
    let msg = err
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| err.downcast_ref::<&'static str>().copied())
        .expect("panic payload should be a string message");
    assert!(
        msg.contains("in_env requires the term's own Env"),
        "unexpected panic payload: {msg}"
    );
}

fn exercise_full_codec_and_collections<'a>(env: Env<'a>, _atoms: &AtomTable) {
    // 1. Asymmetric `i61` boundaries + `u64::MAX` + `i128::MIN/MAX` + `u128::MAX`
    let small_min_t = SMALL_MIN.encode(env);
    assert_eq!(small_min_t.raw().tag(), TAG_SMALL);
    assert_eq!(small_min_t.decode::<i64>().unwrap(), SMALL_MIN);

    let small_max_t = SMALL_MAX.encode(env);
    assert_eq!(small_max_t.raw().tag(), TAG_SMALL);
    assert_eq!(small_max_t.decode::<i64>().unwrap(), SMALL_MAX);

    let pos_2p60 = (SMALL_MAX as u64) + 1;
    let big_2p60 = pos_2p60.encode(env);
    assert_ne!(big_2p60.raw().tag(), TAG_SMALL);
    assert_eq!(big_2p60.decode::<u64>().unwrap(), pos_2p60);
    assert_eq!(big_2p60.decode::<i64>().unwrap(), pos_2p60 as i64);

    let neg_below = SMALL_MIN - 1;
    let big_neg = neg_below.encode(env);
    assert_ne!(big_neg.raw().tag(), TAG_SMALL);
    assert_eq!(big_neg.decode::<i64>().unwrap(), neg_below);

    for v in [0u64, 1, SMALL_MAX as u64, pos_2p60, u64::MAX] {
        assert_eq!(v.encode(env).decode::<u64>().unwrap(), v);
    }
    for v in [i128::MIN, -1, 0, 1, i128::MAX] {
        assert_eq!(v.encode(env).decode::<i128>().unwrap(), v);
    }
    for v in [0u128, 1, u128::MAX] {
        assert_eq!(v.encode(env).decode::<u128>().unwrap(), v);
    }

    // Narrow int range validation
    assert_eq!(127i8.encode(env).decode::<i8>().unwrap(), 127);
    assert!(128i16.encode(env).decode::<i8>().is_err());
    assert_eq!(255u8.encode(env).decode::<u8>().unwrap(), 255);
    assert!(256u16.encode(env).decode::<u8>().is_err());

    // 2. Unit, bool, Truthy, Option, ErlOption, Result, floats
    assert_eq!(().encode(env).decode::<()>().unwrap(), ());
    assert!(true.encode(env).decode::<bool>().unwrap());
    assert!(!false.encode(env).decode::<bool>().unwrap());
    assert!(Truthy::decode(42i64.encode(env)).unwrap().0);
    assert!(!Truthy::decode(false.encode(env)).unwrap().0);
    assert!(
        !Truthy::decode(env.intern_atom("nil").unwrap().to_term(env))
            .unwrap()
            .0
    );

    assert_eq!(
        Some(99i64).encode(env).decode::<Option<i64>>().unwrap(),
        Some(99)
    );
    assert_eq!(
        None::<i64>.encode(env).decode::<Option<i64>>().unwrap(),
        None
    );
    // Option<NifAtom> decodes `nil` atom as Some(nil)
    let nil_atom = env.intern_atom("nil").unwrap();
    assert_eq!(
        nil_atom.to_term(env).decode::<Option<NifAtom>>().unwrap(),
        Some(nil_atom)
    );
    assert_eq!(
        ErlOption::<i64>::none()
            .encode(env)
            .decode::<ErlOption<i64>>()
            .unwrap(),
        ErlOption::none()
    );
    assert_eq!(
        Ok::<_, NifAtom>(77i64)
            .encode(env)
            .decode::<Result<i64, NifAtom>>()
            .unwrap(),
        Ok(77)
    );
    assert_eq!(
        Err::<i64, _>(NifAtom::badarg())
            .encode(env)
            .decode::<Result<i64, NifAtom>>()
            .unwrap(),
        Err(NifAtom::badarg())
    );

    // Floats: finite vs NaN, -0.0 vs +0.0
    assert_eq!(3.25f64.encode(env).decode::<f64>().unwrap(), 3.25);
    assert_eq!(42i64.encode(env).decode::<f64>().unwrap(), 42.0);
    let pos0 = 0.0f64.encode(env);
    let neg0 = (-0.0f64).encode(env);
    assert!(!pos0.eq_exact(neg0));
    assert!(pos0.eq_arith(neg0));
    assert_eq!(neg0.cmp_exact(pos0), Ordering::Less);
    assert_eq!(neg0.cmp_beam(pos0), Ordering::Equal);

    assert!(!env.is_badarg_marked());
    let _ = f64::NAN.encode(env);
    assert!(env.is_badarg_marked());

    // 3. Strings & Tuples (1..=6)
    let s_term = "hello micro-core".encode(env);
    assert_eq!(s_term.decode::<&str>().unwrap(), "hello micro-core");
    assert_eq!(s_term.decode::<String>().unwrap(), "hello micro-core");

    let tup6 = (1i64, "two", true, NifAtom::ok(), 5u64, -6.5f64).encode(env);
    let dec6: (i64, String, bool, NifAtom, u64, f64) = tup6.decode().unwrap();
    assert_eq!(dec6, (1, "two".to_owned(), true, NifAtom::ok(), 5, -6.5));

    // 4. `<= 32` FlatMap with REVERSED AtomId vs UTF-8 order!
    let z_key = env.intern_atom("z_alpha_rev").unwrap();
    let a_key = env.intern_atom("a_omega_rev").unwrap();
    assert!(z_key.as_u32() < a_key.as_u32());
    let mut small_map = HashMap::new();
    small_map.insert(z_key, 100i64);
    small_map.insert(a_key, 200i64);
    let sm_term = small_map.encode(env);
    assert_eq!(sm_term.get_type(), TermType::Map);
    assert_eq!(sm_term.map_size().unwrap(), 2);
    assert_eq!(
        sm_term.map_get(z_key).unwrap().decode::<i64>().unwrap(),
        100
    );
    assert_eq!(
        sm_term.map_get(a_key).unwrap().decode::<i64>().unwrap(),
        200
    );
    let sm_roundtrip: HashMap<NifAtom, i64> = sm_term.decode().unwrap();
    assert_eq!(sm_roundtrip, small_map);

    let sm_updated = sm_term.map_put(z_key, 999i64).unwrap();
    assert_eq!(
        sm_updated.map_get(z_key).unwrap().decode::<i64>().unwrap(),
        999
    );
    let sm_removed = sm_updated.map_remove(a_key).unwrap();
    assert_eq!(sm_removed.map_size().unwrap(), 1);

    // 5. `> 32` HAMT promotion & lookup (both atom keys and compound String keys!)
    let mut hamt_atoms = HashMap::new();
    for i in 0..48 {
        let k = env.intern_atom(&format!("hamt_k_{i:02}")).unwrap();
        hamt_atoms.insert(k, i as i64 * 11);
    }
    let hamt_term = hamt_atoms.encode(env);
    assert_eq!(hamt_term.map_size().unwrap(), 48);
    assert_eq!(
        hamt_term.decode::<HashMap<NifAtom, i64>>().unwrap(),
        hamt_atoms
    );
    let iter_count = MapIterator::new(hamt_term).unwrap().count();
    assert_eq!(iter_count, hamt_atoms.len());

    let mut hamt_strs = HashMap::new();
    for i in 0..40 {
        hamt_strs.insert(format!("compound_key_{i:02}"), i as i64);
    }
    let hs_term = hamt_strs.encode(env);
    assert_eq!(hs_term.map_size().unwrap(), 40);
    assert_eq!(
        hs_term
            .map_get("compound_key_27")
            .unwrap()
            .decode::<i64>()
            .unwrap(),
        27
    );
    assert_eq!(hs_term.decode::<HashMap<String, i64>>().unwrap(), hamt_strs);

    // 6. 5,000-deep list iterative encode/decode (0 stack overflow!)
    let deep_vec: Vec<i64> = (0..5_000).collect();
    let deep_term = deep_vec.encode(env);
    assert_eq!(deep_term.list_length().unwrap(), 5_000);
    let mut iter = ListIterator::new(deep_term).unwrap();
    assert_eq!(iter.next().unwrap().decode::<i64>().unwrap(), 0);
    let decoded_vec: Vec<i64> = deep_term.decode().unwrap();
    assert_eq!(decoded_vec, deep_vec);
}

#[test]
fn dual_arena_parity_with_tiny_16_word_young_tag_overflow_and_zero_origin_leak() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();
    let base_bin = Binary::live_bytes();

    let atoms = Arc::new(AtomTable::with_bootstrap());

    // Arena A: `NifEnv` over `BifCtx` with TINY `16`-word `Young` forcing pervasive `TAG_OVERFLOW` spills!
    {
        let mut owner = RegionOwner::with_capacity(16, 16);
        let (root_raw, ov) = owner
            .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
                exercise_full_codec_and_collections(env, &atoms);
                // Build a fresh nested term that definitely spills through
                // `TAG_OVERFLOW`, then reverse it; the retained root is decoded
                // below after minor GC.
                let deep: Vec<i64> = (0..5_000).collect();
                let list_t = deep.encode(env);
                assert_eq!(list_t.raw().tag(), TAG_OVERFLOW);
                let rev_t = list_t.list_reverse().unwrap();
                assert_eq!(rev_t.raw().tag(), TAG_OVERFLOW);
                rev_t.raw()
            })
            .unwrap();
        assert!(ov.is_some(), "16-word Young MUST spill to OverflowScratch");

        let mut roots = [root_raw];
        owner.collect_minor(&mut roots, ov.as_ref());
        owner
            .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
                let decoded: Vec<i64> = env.brand_raw(roots[0]).decode().unwrap();
                let expected: Vec<i64> = (0..5_000).rev().collect();
                assert_eq!(decoded, expected);
            })
            .unwrap();
    }
    assert_eq!(Processes::live_bytes(), base_proc);
    assert_eq!(Binary::live_bytes(), base_bin);

    // Arena B: `OwnedEnv` (`DetachedArena`) + `save` + `load` + `extract_detached` + `clear` + `Drop`
    {
        let mut owned = OwnedEnv::with_atoms(Arc::clone(&atoms));
        let saved = owned.run(|env| {
            exercise_full_codec_and_collections(env, &atoms);
            let deep: Vec<i64> = (0..5_000).collect();
            let t = (deep, "detached-ok").encode(env);
            env.save(t).unwrap()
        });
        owned.run(|env| {
            let loaded = saved.load(env).unwrap();
            let (v, s): (Vec<i64>, String) = loaded.decode().unwrap();
            assert_eq!(v.len(), 5_000);
            assert_eq!(s, "detached-ok");
        });

        let slab = owned.extract_detached(&saved).unwrap();
        // `extract_detached` cleared `owned`; `owned.load(&saved)` must fail!
        owned.run(|env| {
            assert!(env.load(&saved).is_err());
        });
        assert_eq!(slab.root.ptr_space(), SPACE_DETACHED);

        // Verify `TurnRead` directly over `DetachedTermSlab` AND `copy_into_heap`!
        slab.with_turn_read(&[RawWord::nil()], |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(2));
        });
        let mut receiver = RegionOwner::with_capacity(64, 64);
        let (copied_raw, ov_r) = receiver
            .with_heap_mut(|heap| slab.copy_into_heap(heap).unwrap())
            .unwrap();
        let mut r_roots = [copied_raw];
        if ov_r.is_some() {
            receiver.collect_minor(&mut r_roots, ov_r.as_ref());
        }
        drop(ov_r);
        receiver
            .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
                let (v, s): (Vec<i64>, String) = env.brand_raw(r_roots[0]).decode().unwrap();
                assert_eq!(v.len(), 5_000);
                assert_eq!(s, "detached-ok");
            })
            .unwrap();
        drop(slab);
        drop(receiver);
        owned.clear();
        assert_eq!(Processes::live_bytes(), base_proc);
        assert_eq!(Binary::live_bytes(), base_bin);
    }

    assert_eq!(Processes::live_bytes(), base_proc);
    assert_eq!(Binary::live_bytes(), base_bin);
}

#[test]
fn zero_copy_owned_binary_subbinary_heap_bin_pin_and_bitstring_limits() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();
    let base_bin = Binary::live_bytes();

    // 1. `MAX_NIF_BINARY_BYTES` cap -> `None` / `false`
    assert!(OwnedNifBinary::new(MAX_NIF_BINARY_BYTES + 1).is_none());
    let mut small_owned = OwnedNifBinary::new(32).unwrap();
    assert!(!small_owned.realloc(MAX_NIF_BINARY_BYTES + 1));
    assert!(small_owned.realloc(128));
    drop(small_owned);

    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(16, 16);

    owner
        .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
            // 2. Zero-copy `OwnedNifBinary::release` (> 64 B) + `NifBinary::from_term` + `make_subbinary`
            let mut owned = OwnedNifBinary::new(1024).unwrap();
            for (i, b) in owned.as_mut_slice().iter_mut().enumerate() {
                *b = (i & 0xFF) as u8;
            }
            let orig_ptr = owned.as_slice().as_ptr() as usize;
            let released = owned.release(env);
            assert_eq!(released.get_type(), TermType::Binary);

            let bin = NifBinary::from_term(released).unwrap();
            assert_eq!(bin.as_slice().as_ptr() as usize, orig_ptr);
            assert_eq!(bin.len(), 1024);

            let sub = bin.make_subbinary(100, 128).unwrap();
            assert_eq!(sub.as_slice().as_ptr() as usize, orig_ptr + 100);
            assert_eq!(sub.as_slice()[0], 100u8);
            assert!(bin.make_subbinary(1000, 100).is_err());

            // 3. `NewBinary` (<= 64 B inline & > 64 B zero-copy)
            let mut nb_small = NewBinary::new(env, 12).unwrap();
            nb_small.as_mut_slice().copy_from_slice(b"hello-inline");
            let nb_small_t: NifTerm<'_> = nb_small.into();
            assert_eq!(nb_small_t.decode::<&str>().unwrap(), "hello-inline");

            let mut nb_large = NewBinary::new(env, 256).unwrap();
            nb_large.as_mut_slice().fill(0xAB);
            let large_ptr = nb_large.as_slice().as_ptr() as usize;
            let nb_large_t: NifTerm<'_> = nb_large.into();
            let nb_large_bin = NifBinary::from_term(nb_large_t).unwrap();
            assert_eq!(nb_large_bin.as_slice().as_ptr() as usize, large_ptr);

            // 4. `HeapBin` (`<= 64 B`) pins into `OriginAlloc<Binary>` and yields `&'a str` even on overflow!
            let s_term = "pinned-heap-bin".encode(env);
            let s_ref: &str = s_term.decode().unwrap();
            assert_eq!(s_ref, "pinned-heap-bin");
            assert!(env.pinned_bytes() >= 15);
        })
        .unwrap();

    // Verify `SubBin` bitstring rejection (`bit_len % 8 != 0`) vs `NifBitstring` view
    // (both directly in `TAG_OVERFLOW` inside the same call AND after `collect_minor`)!
    let ((bs_unaligned, bs_byte_mult), ov_bs) = owner
        .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
            let root = OwnedNifBinary::from_slice(&[0b1011_0101, 0b1100_1010, 0xFF])
                .unwrap()
                .release(env);
            let bs_unaligned = env.alloc_sub_bitstring(root, 3, 13).unwrap();
            let bs_byte_mult = env.alloc_sub_bitstring(root, 3, 16).unwrap();

            assert_eq!(bs_unaligned.get_type(), TermType::Bitstring);
            assert!(!bs_unaligned.is_binary());
            assert!(bs_unaligned.is_bitstring());
            assert!(NifBinary::from_term(bs_unaligned).is_err());

            let view = NifBitstring::from_term(bs_unaligned).unwrap();
            assert_eq!(view.bit_len(), 13);
            assert!(!view.is_byte_aligned());
            assert!(view.as_binary().is_none());
            // `[0b1011_0101, 0b1100_1010]` starting at bit 3 for 13 bits = `10101_11001010` = `0b1_0101_1100_1010`
            assert_eq!(view.read_bits_u64(0, 13), Some(0b1_0101_1100_1010));

            assert_eq!(bs_byte_mult.get_type(), TermType::Binary);
            let b_mult = NifBinary::from_term(bs_byte_mult).unwrap();
            assert_eq!(b_mult.as_slice(), &[0b1010_1110, 0b0101_0111]);

            (bs_unaligned.raw(), bs_byte_mult.raw())
        })
        .unwrap();
    let mut bs_roots = [bs_unaligned, bs_byte_mult];
    owner.collect_minor(&mut bs_roots, ov_bs.as_ref());
    drop(ov_bs);

    owner
        .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
            let t_unaligned = env.brand_raw(bs_roots[0]);
            assert_eq!(t_unaligned.get_type(), TermType::Bitstring);
            assert!(NifBinary::from_term(t_unaligned).is_err());
            let view = NifBitstring::from_term(t_unaligned).unwrap();
            assert_eq!(view.read_bits_u64(0, 13), Some(0b1_0101_1100_1010));

            let t_mult = env.brand_raw(bs_roots[1]);
            assert_eq!(t_mult.get_type(), TermType::Binary);
            assert_eq!(
                NifBinary::from_term(t_mult).unwrap().as_slice(),
                &[0b1010_1110, 0b0101_0111]
            );
        })
        .unwrap();

    // Check zero-copy pointer preservation through `OwnedEnv::extract_detached`!
    {
        let mut owned_env = OwnedEnv::new();
        let (saved, ptr_addr) = owned_env.run(|env| {
            let mut ob = OwnedNifBinary::new(512).unwrap();
            ob.as_mut_slice().fill(0x5C);
            let addr = ob.as_slice().as_ptr() as usize;
            let term = ob.release(env);
            (env.save(term).unwrap(), addr)
        });
        let slab = owned_env.extract_detached(&saved).unwrap();
        let mut recv = RegionOwner::with_capacity(64, 64);
        let (copied, _) = recv
            .with_heap_mut(|heap| slab.copy_into_heap(heap).unwrap())
            .unwrap();
        recv.with_turn_read(copied, |read, bw| {
            assert_eq!(offheap_buffer_ptr(read, bw), Some(ptr_addr));
        })
        .unwrap();
        drop(slab);
        owned_env.clear();
    }

    drop(owner);
    assert_eq!(Processes::live_bytes(), base_proc);
    assert_eq!(Binary::live_bytes(), base_bin);
}

#[test]
fn unaligned_byte_multiple_window_reconstructs_shifted_bytes() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(64, 32);
    owner
        .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
            // A 520-bit (65-byte) window at bit offset 3 spans every root byte
            // of a 66-byte binary, ending inside the last one, and lands above
            // the 64-byte on-heap limit.
            let root_bytes: Vec<u8> = (0..66u32).map(|i| (i * 37 + 11) as u8).collect();
            let root = OwnedNifBinary::from_slice(&root_bytes)
                .unwrap()
                .release(env);
            let window = env.alloc_sub_bitstring(root, 3, 520).unwrap();
            let bin = NifBinary::from_term(window).unwrap();
            let expected: Vec<u8> = (0..65usize)
                .map(|i| (root_bytes[i] << 3) | (root_bytes[i + 1] >> 5))
                .collect();
            assert_eq!(bin.as_slice(), expected.as_slice());
        })
        .unwrap();
}

#[test]
fn resource_arc_keep_ref_survives_retire_until_both_nif_env_and_owned_env_drop() {
    #[derive(Debug, PartialEq)]
    struct GuardedPayload {
        id: u64,
        tag: &'static str,
    }

    let dtor_ran = Arc::new(AtomicBool::new(false));
    let dtor_count = Arc::new(AtomicUsize::new(0));
    let cold = SharedColdResourceTable::new();
    let dtor_flag = Arc::clone(&dtor_ran);
    let dtor_cnt = Arc::clone(&dtor_count);
    let (res_cold, res_arc) = cold.alloc_resource_arc(
        Arc::new(GuardedPayload {
            id: 777,
            tag: "keep-ref",
        }),
        Some(Box::new(move |any| {
            let p = any.downcast_ref::<GuardedPayload>().unwrap();
            assert_eq!(p.id, 777);
            dtor_flag.store(true, AtomicOrd::SeqCst);
            dtor_cnt.fetch_add(1, AtomicOrd::SeqCst);
        })),
    );

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut owner = RegionOwner::with_capacity(64, 64);
    let mut owned_env = OwnedEnv::with_atoms(Arc::clone(&atoms));

    let saved = owner
        .with_nif_env(&atoms, ResourceTableRef::Shared(&cold), None, |nif_env| {
            // 1. Pass `ResourceArc` into `NifEnv`
            let term = res_arc.encode(nif_env);
            assert_eq!(term.get_type(), TermType::Ref);
            let decoded: ResourceArc<GuardedPayload> = term.decode().unwrap();
            assert_eq!(decoded.id, 777);

            // 2. Drop local `ResourceArc` handles (NifEnv still holds keep-ref!)
            drop(decoded);
            drop(res_arc);

            // 3. Store into `OwnedEnv` while `NifEnv` is live
            let saved = owned_env.save(term).unwrap();

            // 4. Retire from `ColdResourceTable` while BOTH `NifEnv` and `OwnedEnv` are alive!
            assert!(cold.retire_handle(res_cold.id()));
            let _ = cold.drain_finalizers();
            assert!(
                !dtor_ran.load(AtomicOrd::SeqCst),
                "destructor must NOT run while NifEnv + OwnedEnv hold keep-refs"
            );

            saved
        })
        .unwrap()
        .0;

    // 5. `NifEnv` has dropped, but `OwnedEnv` STILL holds the keep-ref!
    let _ = cold.drain_finalizers();
    assert!(
        !dtor_ran.load(AtomicOrd::SeqCst),
        "destructor must NOT run after NifEnv drops while OwnedEnv still holds keep-ref"
    );

    // Verify `OwnedEnv` can still decode `ResourceArc<GuardedPayload>`!
    owned_env.run(|oenv| {
        let t = saved.load(oenv).unwrap();
        let dec: ResourceArc<GuardedPayload> = t.decode().unwrap();
        assert_eq!(dec.id, 777);
        assert_eq!(dec.tag, "keep-ref");
    });

    // 6. Drop `OwnedEnv` -> final keep-ref releases -> destructor runs on drain!
    drop(owned_env);
    let stats = cold.drain_finalizers();
    assert_eq!(stats.drained_resources, 1);
    assert!(dtor_ran.load(AtomicOrd::SeqCst));
    assert_eq!(dtor_count.load(AtomicOrd::SeqCst), 1);

    // Also verify `SharedColdResourceTable` + `env.alloc_resource_with_dtor` + `extract_detached`!
    let shared_dtor = Arc::new(AtomicUsize::new(0));
    let shared = Arc::new(SharedColdResourceTable::new());
    let mut owned2 = OwnedEnv::with_atoms_and_resources(Arc::clone(&atoms), Arc::clone(&shared));
    let cnt_clone = Arc::clone(&shared_dtor);
    let saved2 = owned2.run(|env| {
        let arc = env
            .alloc_resource_with_dtor(999u64, move |_| {
                cnt_clone.fetch_add(1, AtomicOrd::SeqCst);
            })
            .unwrap();
        let hid = arc.handle().unwrap();
        let t = arc.encode(env);
        drop(arc);
        assert!(shared.retire_handle(hid));
        let _ = shared.drain_finalizers();
        assert_eq!(shared_dtor.load(AtomicOrd::SeqCst), 0);
        (env.save(t).unwrap(), hid)
    });
    let slab = owned2.extract_detached(&saved2.0).unwrap();
    let _ = shared.drain_finalizers();
    assert_eq!(
        shared_dtor.load(AtomicOrd::SeqCst),
        0,
        "DetachedTermSlab must retain keep-ref until dropped"
    );
    drop(slab);
    let stats2 = shared.drain_finalizers();
    assert_eq!(stats2.drained_resources, 1);
    assert_eq!(shared_dtor.load(AtomicOrd::SeqCst), 1);
}

#[test]
fn otp29_differential_11_term_ranks_reverse_atom_order_and_phash2_dual_arena() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    // Intern `"z_early"` BEFORE `"a_late"` so `AtomId("z_early") < AtomId("a_late")` (reversed vs UTF-8!)
    let z_early = atoms.intern("z_early");
    let a_late = atoms.intern("a_late");
    assert!(z_early < a_late);

    fn build_11_ranks<'a>(
        env: Env<'a>,
        atoms: &AtomTable,
        z_early: u32,
        a_late: u32,
    ) -> Vec<(&'static str, NifTerm<'a>)> {
        let ext_fun = env.alloc_ext_fun("erlang", "hd", 1).unwrap();
        let raw_bin = [0xA0u8];
        let bin_t =
            NifBinary::from_owned(OwnedNifBinary::from_slice(&raw_bin).unwrap(), env).to_term(env);
        let bitstr_t = env.alloc_sub_bitstring(bin_t, 0, 3).unwrap();
        let z_atom = NifAtom::from_table(atoms, z_early);
        let a_atom = NifAtom::from_table(atoms, a_late);
        let mut flat_rev = HashMap::new();
        flat_rev.insert(z_atom, 1i64);
        flat_rev.insert(a_atom, 2i64);

        let mut flat_b = HashMap::new();
        flat_b.insert(z_atom, 1i64);
        flat_b.insert(a_atom, 3i64);

        vec![
            ("int_neg", (-5i64).encode(env)),
            ("bigint", (1u128 << 80).encode(env)),
            ("float", 3.5f64.encode(env)),
            ("atom_a", a_atom.to_term(env)),
            ("atom_z", z_atom.to_term(env)),
            ("ref", env.make_ref()),
            ("fun", ext_fun),
            ("port", env.brand_raw(RawWord::port(7, 0))),
            ("pid", env.brand_raw(RawWord::local_pid(0, 1, 9))),
            ("tuple_empty", ().encode(env)),
            ("tuple_2", (1i64, NifAtom::ok()).encode(env)),
            ("map_a", flat_rev.encode(env)),
            ("map_b", flat_b.encode(env)),
            ("nil", NifTerm::list_new_empty(env)),
            ("cons", vec![1i64, 2].encode(env)),
            ("bitstr", bitstr_t),
            ("bin", "abc".encode(env)),
        ]
    }

    // OTP 29 oracle pairwise matrix for the 11 ranks + reversed-atom map order + phash2!
    let erl_script = r##"
        R = erlang:make_ref(),
        F = fun erlang:hd/1,
        Port = erlang:list_to_port("#Port<0.1>"),
        Pid = self(),
        Terms = [
            -5,
            (1 bsl 80),
            3.5,
            a_late,
            z_early,
            R,
            F,
            Port,
            Pid,
            {},
            {1, ok},
            #{z_early => 1, a_late => 2},
            #{z_early => 1, a_late => 3},
            [],
            [1, 2],
            <<5:3>>,
            <<"abc">>
        ],
        Cmp = fun(A, B) -> if A < B -> "<"; A > B -> ">"; true -> "=" end end,
        Matrix = [[Cmp(A, B) || B <- Terms] || A <- Terms],
        H = [
            erlang:phash2(-5),
            erlang:phash2(1 bsl 80),
            erlang:phash2(3.5),
            erlang:phash2(a_late),
            erlang:phash2({1, ok}),
            erlang:phash2(#{z_early => 1, a_late => 2}),
            erlang:phash2([1, 2]),
            erlang:phash2(<<5:3>>),
            erlang:phash2(<<"abc">>)
        ],
        io:format("~s|~w~n", [lists:flatten(Matrix), H]).
    "##;
    let erl_out = run_erl(erl_script);
    let (erl_matrix, erl_hashes) = erl_out.split_once('|').unwrap();

    let verify_arena = |terms: Vec<(&'static str, NifTerm<'_>)>| {
        let mut matrix = String::new();
        for (_, a) in &terms {
            for (_, b) in &terms {
                let ch = match a.cmp_beam(*b) {
                    Ordering::Less => '<',
                    Ordering::Greater => '>',
                    Ordering::Equal => '=',
                };
                matrix.push(ch);
            }
        }
        assert_eq!(
            matrix, erl_matrix,
            "11-rank OTP 29 ordering matrix mismatch"
        );

        let by_name = |n: &str| terms.iter().find(|(k, _)| *k == n).unwrap().1;
        let hashes = vec![
            by_name("int_neg").hash_phash2().unwrap(),
            by_name("bigint").hash_phash2().unwrap(),
            by_name("float").hash_phash2().unwrap(),
            by_name("atom_a").hash_phash2().unwrap(),
            by_name("tuple_2").hash_phash2().unwrap(),
            by_name("map_a").hash_phash2().unwrap(),
            by_name("cons").hash_phash2().unwrap(),
            by_name("bitstr").hash_phash2().unwrap(),
            by_name("bin").hash_phash2().unwrap(),
        ];
        let dream_hashes = format!(
            "[{}]",
            hashes
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        );
        assert_eq!(dream_hashes, erl_hashes, "OTP 29 phash2 mismatch");
    };

    // 1. Check in `NifEnv` with tiny `16`-word `Young` (forces `TAG_OVERFLOW` across all 11 ranks!)
    let mut owner = RegionOwner::with_capacity(16, 16);
    owner
        .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
            let terms = build_11_ranks(env, &atoms, z_early, a_late);
            verify_arena(terms);
        })
        .unwrap();

    // 2. Check in `OwnedEnv` (`DetachedArena`)
    let mut owned = OwnedEnv::with_atoms(Arc::clone(&atoms));
    owned.run(|env| {
        let terms = build_11_ranks(env, &atoms, z_early, a_late);
        verify_arena(terms);
    });
}

#[test]
fn adversarial_boxed_hamt_gc_relocation_dedup_utf8_improper_list_and_pin_stability() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();
    let base_bin = Binary::live_bytes();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut owner = RegionOwner::with_capacity(16, 16);

    // 1. Value-hashed compound-key HAMT (> 32 String & Tuple keys) relocated across TWO Minor GCs
    // (`OverflowScratch` -> `SPACE_YOUNG` -> `SPACE_OLD`) AND `OwnedEnv` -> `DetachedTermSlab`!
    let mut expected_compound: HashMap<(i64, String), u128> = HashMap::new();
    for i in 0..40 {
        expected_compound.insert(
            (i, format!("boxed_hamt_key_{i:02}")),
            (1u128 << 80) + i as u128,
        );
    }

    let (mut hamt_raw, ov0) = owner
        .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
            let t = expected_compound.encode(env);
            assert_eq!(t.get_type(), TermType::Map);
            assert_eq!(t.map_size().unwrap(), 40);
            t.raw()
        })
        .unwrap();
    assert!(ov0.is_some());
    // Minor GC #1: `OverflowScratch` -> `SPACE_YOUNG` (every boxed key pointer address changes!)
    owner.collect_minor(core::slice::from_mut(&mut hamt_raw), ov0.as_ref());
    drop(ov0);
    // Minor GC #2: `SPACE_YOUNG` -> `SPACE_OLD` (every boxed key pointer address changes AGAIN!)
    owner.collect_minor(core::slice::from_mut(&mut hamt_raw), None);

    let mut owned_env = OwnedEnv::with_atoms(Arc::clone(&atoms));
    let saved_hamt = owner
        .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
            let t = env.brand_raw(hamt_raw);
            for i in 0..40 {
                let probe_key = (i, format!("boxed_hamt_key_{i:02}"));
                let val: u128 = t.map_get(&probe_key).unwrap().decode().unwrap();
                assert_eq!(val, (1u128 << 80) + i as u128);
            }
            assert!(t.map_get((999i64, "missing_key".to_owned())).is_err());
            let decoded: HashMap<(i64, String), u128> = t.decode().unwrap();
            assert_eq!(decoded, expected_compound);
            owned_env.save(t).unwrap()
        })
        .unwrap()
        .0;

    let slab = owned_env.extract_detached(&saved_hamt).unwrap();
    let mut recv_owner = RegionOwner::with_capacity(32, 32);
    recv_owner
        .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
            let t = slab.copy_into_env(env).unwrap();
            let v17: u128 = t
                .map_get((17i64, "boxed_hamt_key_17".to_owned()))
                .unwrap()
                .decode()
                .unwrap();
            assert_eq!(v17, (1u128 << 80) + 17);
            assert!(t.map_get((17i64, "nope".to_owned())).is_err());
        })
        .unwrap();
    drop(slab);
    drop(recv_owner);

    // 2. All 13 Rustler `TermType` variants + `HashMap` exact-key dedup + `map_from_arrays` dup rejection
    owner
        .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
            let nil_atom = env.intern_atom("nil").unwrap();
            let mut opt_map: HashMap<Option<NifAtom>, i64> = HashMap::new();
            opt_map.insert(None, 10);
            opt_map.insert(Some(nil_atom), 20);
            assert_eq!(opt_map.len(), 2);
            let opt_map_term = opt_map.encode(env);
            assert_eq!(
                opt_map_term.map_size().unwrap(),
                1,
                "None and Some(nil) encode to the same Erlang atom `nil` and must deduplicate"
            );

            let mut erl_opt_map: HashMap<ErlOption<NifAtom>, i64> = HashMap::new();
            erl_opt_map.insert(ErlOption::none(), 1);
            erl_opt_map.insert(ErlOption::some(NifAtom::undefined()), 2);
            assert_eq!(erl_opt_map.encode(env).map_size().unwrap(), 1);

            // `map_from_arrays` must reject duplicate exact keys (including boxed keys!)
            let k1 = "dup_str".encode(env);
            let k2 = "dup_str".encode(env);
            let v1 = 1i64.encode(env);
            let v2 = 2i64.encode(env);
            assert!(NifTerm::map_from_arrays(env, &[k1, k2], &[v1, v2]).is_err());

            // Verify all 13 `TermType` variants
            assert_eq!(NifAtom::ok().to_term(env).get_type(), TermType::Atom);
            assert_eq!("bin".encode(env).get_type(), TermType::Binary);
            let root_b = OwnedNifBinary::from_slice(&[0xAB, 0xCD, 0xEF])
                .unwrap()
                .release(env);
            assert_eq!(
                env.alloc_sub_bitstring(root_b, 1, 5).unwrap().get_type(),
                TermType::Bitstring
            );
            assert_eq!(NifTerm::list_new_empty(env).get_type(), TermType::EmptyList);
            assert_eq!(vec![1i64].encode(env).get_type(), TermType::List);
            assert_eq!(1.5f64.encode(env).get_type(), TermType::Float);
            assert_eq!(
                env.alloc_ext_fun("erlang", "abs", 1).unwrap().get_type(),
                TermType::Fun
            );
            assert_eq!(42i64.encode(env).get_type(), TermType::Integer);
            assert_eq!((1u128 << 80).encode(env).get_type(), TermType::Integer);
            assert_eq!(NifTerm::map_new(env).get_type(), TermType::Map);
            assert_eq!(env.brand_raw(hamt_raw).get_type(), TermType::Map);
            assert_eq!(
                env.brand_raw(RawWord::local_pid(0, 1, 5)).get_type(),
                TermType::Pid
            );
            assert_eq!(
                env.brand_raw(RawWord::port(3, 0)).get_type(),
                TermType::Port
            );
            assert_eq!(env.make_ref().get_type(), TermType::Ref);
            assert_eq!(().encode(env).get_type(), TermType::Tuple);
            assert_eq!((1i64, 2i64).encode(env).get_type(), TermType::Tuple);

            // 3. `f64::decode` Rustler 0.37.4 contract: `i64` range succeeds, `> i64::MAX` fails!
            let pos_2p60 = ((SMALL_MAX as u64) + 1).encode(env);
            assert_eq!(
                pos_2p60.decode::<f64>().unwrap(),
                ((SMALL_MAX as u64) + 1) as f64
            );
            assert_eq!(
                i64::MIN.encode(env).decode::<f64>().unwrap(),
                i64::MIN as f64
            );
            assert!(u64::MAX.encode(env).decode::<f64>().is_err());
            assert!((1u128 << 80).encode(env).decode::<f64>().is_err());

            // 4. Invalid UTF-8 rejected on `&str` / `String`, accepted on `&[u8]` / `NifBinary`
            let bad_utf8 = OwnedNifBinary::from_slice(&[0xFF, 0xFE, 0x80])
                .unwrap()
                .release(env);
            assert_eq!(bad_utf8.decode::<&[u8]>().unwrap(), &[0xFF, 0xFE, 0x80]);
            assert!(bad_utf8.decode::<&str>().is_err());
            assert!(bad_utf8.decode::<String>().is_err());

            // 5. `make_subbinary` on bit-unaligned byte-aligned SubBin (`bit_off_rem != 0`)
            let unaligned_bytes = env.alloc_sub_bitstring(root_b, 4, 16).unwrap();
            let nb = NifBinary::from_term(unaligned_bytes).unwrap();
            assert_eq!(nb.as_slice(), &[0xBC, 0xDE]);
            let sub_nb = nb.make_subbinary(1, 1).unwrap();
            assert_eq!(sub_nb.as_slice(), &[0xDE]);
            assert_eq!(
                NifBinary::from_term(sub_nb.to_term(env))
                    .unwrap()
                    .as_slice(),
                &[0xDE]
            );
            assert!(nb.make_subbinary(usize::MAX, 1).is_err());

            // 6. Multi-page `CallPinArena` `&'a [u8]` stability across 80 `HeapBin` + 24 `RefcBin` pins!
            let mut held_slices: Vec<(&[u8], Vec<u8>)> = Vec::new();
            for i in 0..80u8 {
                let expected = vec![i ^ 0x5A; (i as usize % 40) + 1];
                let t = OwnedNifBinary::from_slice(&expected).unwrap().release(env);
                let s: &[u8] = t.decode().unwrap();
                held_slices.push((s, expected));
            }
            for i in 0..24u8 {
                let expected = vec![i.wrapping_mul(7); 128 + i as usize];
                let t = OwnedNifBinary::from_slice(&expected).unwrap().release(env);
                let s: &[u8] = t.decode().unwrap();
                held_slices.push((s, expected));
            }
            for (borrowed, expected) in &held_slices {
                assert_eq!(*borrowed, expected.as_slice());
            }

            // 7. `make_badarg_term` returns `NON_VALUE` (never masquerades as `[]`)
            let nan_t = f64::NAN.encode(env);
            assert_eq!(nan_t.get_type(), TermType::Unknown);
            assert!(!nan_t.is_list());
            assert!(nan_t.decode::<Vec<i64>>().is_err());
            assert!(f64::INFINITY.encode(env).decode::<f64>().is_err());
        })
        .unwrap();

    // 8. Improper list `[1, 2 | 3]` + `serde_badarg_then_raise` + `> 255`-char atom checks + `Slab::copy_into_env` keep-ref
    owner
        .with_bif_ctx(|ctx| {
            let tail = BifVal::small(BIF_RAW, 3);
            let c2 = ctx.cons(BifVal::small(BIF_RAW, 2), tail);
            let improper = ctx.cons(BifVal::small(BIF_RAW, 1), c2);
            with_nif_env(ctx, &atoms, ResourceTableRef::None, None, |env| {
                let imp_t = env.brand_raw(improper.raw(dreamvm_core_bif::BIF_RAW));
                assert_eq!(imp_t.get_type(), TermType::List);
                assert!(imp_t.list_length().is_err());
                assert!(imp_t.list_reverse().is_err());
                assert!(imp_t.decode::<Vec<i64>>().is_err());
                let mut it = imp_t.into_list_iterator().unwrap();
                assert_eq!(
                    it.next_checked().unwrap().unwrap().decode::<i64>().unwrap(),
                    1
                );
                assert_eq!(
                    it.next_checked().unwrap().unwrap().decode::<i64>().unwrap(),
                    2
                );
                assert!(it.next_checked().is_err());

                let overlong = "a".repeat(256);
                assert!(env.intern_atom(&overlong).is_err());
            });

            fn nif_nan_then_raise<'a>(
                env: Env<'a>,
                _args: &[NifTerm<'a>],
            ) -> NifResult<NifTerm<'a>> {
                let _ = f32::NAN.encode(env);
                Err(NifError::RaiseAtom("after_nonfinite"))
            }
            fn nif_err_term_nan<'a>(
                _env: Env<'a>,
                _args: &[NifTerm<'a>],
            ) -> NifResult<NifTerm<'a>> {
                Err(NifError::Term(Box::new(f64::NAN)))
            }
            let mut raised = None;
            let r1 = invoke_rustler_nif_with_exception(
                ctx,
                &atoms,
                ResourceTableRef::None,
                None,
                &[],
                &mut raised,
                nif_nan_then_raise,
            );
            assert!(r1.is_err());
            assert_eq!(raised, Some(RawWord::atom(atoms.intern("after_nonfinite"))));

            let r2 = invoke_rustler_nif(ctx, &atoms, ResourceTableRef::None, &[], nif_err_term_nan);
            assert_eq!(r2.into_result(), Err(BifErr::BadArg));
        })
        .unwrap();

    // 9. `DetachedTermSlab::copy_into_env` retains `ResourceArc` keep-ref even after `slab` drops!
    {
        let dtor_ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&dtor_ran);
        let shared = Arc::new(SharedColdResourceTable::new());
        let mut oenv = OwnedEnv::with_atoms_and_resources(Arc::clone(&atoms), Arc::clone(&shared));
        let saved = oenv.run(|env| {
            let arc = env
                .alloc_resource_with_dtor(4242u64, move |_| {
                    flag.store(true, AtomicOrd::SeqCst);
                })
                .unwrap();
            let hid = arc.handle().unwrap();
            let t = arc.encode(env);
            drop(arc);
            assert!(shared.retire_handle(hid));
            env.save(t).unwrap()
        });
        let slab = oenv.extract_detached(&saved).unwrap();
        let mut recv = RegionOwner::with_capacity(32, 32);
        recv.with_nif_env(&atoms, ResourceTableRef::Shared(&shared), None, |env| {
            let copied_t = slab.copy_into_env(env).unwrap();
            drop(slab);
            let _ = shared.drain_finalizers();
            assert!(
                !dtor_ran.load(AtomicOrd::SeqCst),
                "copy_into_env must keep ResourceArc alive after slab drops while receiver Env is open"
            );
            let dec: ResourceArc<u64> = copied_t.decode().unwrap();
            assert_eq!(*dec, 4242);
        })
        .unwrap();
        let _ = shared.drain_finalizers();
        assert!(dtor_ran.load(AtomicOrd::SeqCst));
    }

    drop(owned_env);
    drop(owner);
    assert_eq!(Processes::live_bytes(), base_proc);
    assert_eq!(Binary::live_bytes(), base_bin);
}

/// Heap-binary bytes are data: a payload word whose low bits match
/// `TAG_OVERFLOW` (here `'_'`, `0x5F`) must not push the copy into overflow.
#[test]
fn slab_copy_keeps_heap_binary_payload_in_young() {
    use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
    for bytes in [&b"negative_plan"[..], &[0xFF; 40][..]] {
        let mut src = RegionOwner::with_capacity(64, 8);
        let (slab, _) = src
            .with_heap_mut(|heap| {
                let word = dreamvm_core_heap::binary::alloc_binary_raw(heap, bytes);
                DetachedTermSlab::from_heap(heap, word).expect("binary detaches")
            })
            .expect("source heap");
        let mut dst = RegionOwner::with_capacity(64, 8);
        let (copied, overflow) = dst
            .with_heap_mut(|heap| slab.copy_into_heap(heap).expect("binary copies"))
            .expect("destination heap");
        assert!(overflow.is_none(), "{bytes:?} fits the young heap");
        assert_ne!(
            copied.0 & 0b111,
            TAG_OVERFLOW,
            "{bytes:?} is a young-heap binary"
        );
    }
}

/// A NIF that creates a new atom on a full table gets `system_limit` in its
/// calling process; existing atoms keep resolving. OTP's `enif_make_atom` would
/// stop the emulator instead (the documented atom-table deviation).
#[test]
fn nif_atom_creation_on_a_full_table_raises_system_limit() {
    let atoms = AtomTable::with_limit(dreamvm_core_word::AtomLimit::from_request(8_192).unwrap());
    let mut n = 0u32;
    while atoms.try_intern(&format!("nif_fill_{n}")).is_ok() {
        n += 1;
    }
    let mut owner = RegionOwner::with_capacity(32, 32);
    owner.with_bif_ctx(|ctx| {
        with_nif_env(ctx, &atoms, ResourceTableRef::None, None, |env| {
            assert!(matches!(
                env.intern_atom("nif_brand_new"),
                Err(NifError::RaiseAtom("system_limit"))
            ));
            assert!(matches!(
                env.intern_atom_latin1(b"nif_brand_new_latin1"),
                Err(NifError::RaiseAtom("system_limit"))
            ));
            assert!(matches!(
                env.alloc_ext_fun("nif_brand_new_mod", "f", 1),
                Err(NifError::RaiseAtom("system_limit"))
            ));
            assert!(env.intern_atom("nif_fill_0").is_ok());
            assert!(env.alloc_ext_fun("nif_fill_0", "nif_fill_0", 1).is_ok());
        });
    });
}

#[test]
fn detached_slab_roundtrips_native_record_with_canonical_layout() {
    use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
    use dreamvm_core_word::{SPACE_YOUNG, TAG_BOXED};

    let mut src = RegionOwner::with_capacity(128, 32);
    let hdr = RawWord::native_rec_header(2, true);
    let identity_word = RawWord(0xCAFE_BABE_0000_0007); // low bits match TAG_OVERFLOW (0b111)
    let (slab, _) = src
        .with_heap_mut(|heap| {
            let keys = heap.alloc_tuple(&[RawWord::atom(1), RawWord::atom(2)]);
            let field0 = heap.alloc_cons(RawWord::small(10), RawWord::nil());
            let field1 = dreamvm_core_heap::binary::alloc_binary_raw(heap, b"payload");
            let base = heap.young_top;
            heap.young[base] = hdr;
            heap.young[base + 1] = identity_word;
            heap.young[base + 2] = keys;
            heap.young[base + 3] = field0;
            heap.young[base + 4] = field1;
            heap.young_top = base + 5;
            let rec = RawWord::direct(TAG_BOXED, SPACE_YOUNG, base);
            DetachedTermSlab::from_heap(heap, rec).expect("native record detaches")
        })
        .expect("source heap");

    let mut dst = RegionOwner::with_capacity(128, 32);
    let (copied, _) = dst
        .with_heap_mut(|heap| slab.copy_into_heap(heap).expect("native record copies"))
        .expect("dest heap");

    let (rec_words, _) = dst
        .with_heap_mut(|heap| {
            let words = heap.object_tail(copied, TAG_BOXED).expect("boxed record");
            [words[0], words[1], words[2], words[3], words[4]]
        })
        .unwrap();
    assert_eq!(rec_words[0], hdr);
    assert_eq!(
        rec_words[1], identity_word,
        "metadata word must not be traced"
    );

    dst.with_turn_read(rec_words[2], |read, kw| {
        assert_eq!(read.tuple_arity(kw), Some(2));
    })
    .unwrap();
    dst.with_turn_read(rec_words[3], |read, cw| {
        let (h, t) = read.as_cons(cw).expect("field0 cons");
        assert_eq!(h.raw().as_small(), Some(10));
        assert!(t.raw().is_nil());
    })
    .unwrap();
    dst.with_turn_read(rec_words[4], |read, bw| {
        assert_eq!(
            dreamvm_core_heap::binary::read_binary(read, bw)
                .expect("field1 binary")
                .as_slice(),
            b"payload"
        );
    })
    .unwrap();
}

#[test]
fn saved_term_and_detached_arena_load_enforce_arena_identity() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut arena_a = OwnedEnv::with_atoms(Arc::clone(&atoms));
    let mut arena_b = OwnedEnv::with_atoms(Arc::clone(&atoms));
    let mut arena_c = OwnedEnv::with_atoms(Arc::clone(&atoms));

    let saved_a = arena_a.run(|env_a| {
        let t = (11i64, "from_a").encode(env_a);
        env_a.save(t).unwrap()
    });
    // Seed arena_b with unrelated data at the same starting word index.
    let _saved_b = arena_b.run(|env_b| {
        let t = (99i64, "from_b").encode(env_b);
        env_b.save(t).unwrap()
    });

    // Cross-arena Env::load must reject saved_a; DetachedArena::load from arena_a into env_b must deep-copy.
    arena_b.run(|env_b| {
        assert!(matches!(env_b.load(&saved_a), Err(NifError::BadArg)));
        let copied = arena_a
            .load(&saved_a, env_b)
            .expect("cross-arena deep copy");
        let decoded: (i64, String) = copied.decode().unwrap();
        assert_eq!(decoded, (11, "from_a".to_owned()));
    });
    // Cross-arena DetachedArena::load (passing arena_a's token to arena_b) must reject saved_a.
    arena_c.run(|env_c| {
        assert!(matches!(
            arena_b.load(&saved_a, env_c),
            Err(NifError::BadArg)
        ));
    });
    assert!(matches!(
        arena_b.extract_detached(&saved_a),
        Err(NifError::BadArg)
    ));
}

#[test]
fn detached_copies_translate_atoms_across_independent_tables() {
    let atoms_a = Arc::new(AtomTable::with_bootstrap());
    let atoms_b = Arc::new(AtomTable::with_bootstrap());
    let atoms_c = Arc::new(AtomTable::with_bootstrap());

    // Diverge dynamic atom indices intentionally across all three tables.
    let _ = atoms_a.intern("alpha_only_a");
    let _ = atoms_b.intern("beta_decoy_b");
    let _ = atoms_c.intern("gamma_decoy_c1");
    let _ = atoms_c.intern("gamma_decoy_c2");

    let mut arena_a = OwnedEnv::with_atoms(Arc::clone(&atoms_a));
    let mut arena_b = OwnedEnv::with_atoms(Arc::clone(&atoms_b));
    let mut arena_c = OwnedEnv::with_atoms(Arc::clone(&atoms_c));

    // Save a term from arena_a into arena_b (different atom tables).
    let saved_in_b = arena_a.run(|env_a| {
        let a = env_a.intern_atom("alpha_only_a").unwrap();
        let b = env_a.intern_atom("second_atom").unwrap();
        let term = (a, vec![b]).encode(env_a);
        arena_b.save(term).unwrap()
    });

    // Verify arena_b reads the original names, not "beta_decoy_b".
    arena_b.run(|env_b| {
        let loaded = env_b.load(&saved_in_b).unwrap();
        let (t0, list): (NifTerm<'_>, Vec<NifTerm<'_>>) = loaded.decode().unwrap();
        assert_eq!(t0.atom_to_string().unwrap(), "alpha_only_a");
        assert_eq!(list[0].atom_to_string().unwrap(), "second_atom");
    });

    // Load from arena_b into arena_c (third table).
    arena_c.run(|env_c| {
        let loaded_c = arena_b.load(&saved_in_b, env_c).unwrap();
        let (t0, list): (NifTerm<'_>, Vec<NifTerm<'_>>) = loaded_c.decode().unwrap();
        assert_eq!(t0.atom_to_string().unwrap(), "alpha_only_a");
        assert_eq!(list[0].atom_to_string().unwrap(), "second_atom");
    });

    // Extract slab from arena_b and copy_into_env into arena_c.
    let slab = arena_b.extract_detached(&saved_in_b).unwrap();
    arena_c.run(|env_c| {
        let imported = slab.copy_into_env(env_c).unwrap();
        let (t0, list): (NifTerm<'_>, Vec<NifTerm<'_>>) = imported.decode().unwrap();
        assert_eq!(t0.atom_to_string().unwrap(), "alpha_only_a");
        assert_eq!(list[0].atom_to_string().unwrap(), "second_atom");
    });
}

#[test]
fn nif_atom_rejects_cross_table_to_term_while_allowing_bootstrap_atoms() {
    let mut arena_a = OwnedEnv::new();
    let mut arena_b = OwnedEnv::new();

    let dyn_a = arena_a.run(|env_a| env_a.intern_atom("owned_by_a").unwrap());
    arena_b.run(|env_b| {
        // Seed arena_b with an unrelated atom at the same numeric slot.
        let _ = env_b.intern_atom("decoy_in_b").unwrap();

        // Bootstrap atoms remain valid across tables.
        assert_eq!(NifAtom::ok().to_term(env_b).atom_to_string().unwrap(), "ok");
        assert!(!env_b.is_badarg_marked());

        // Dynamic atom from arena_a must not silently alias "decoy_in_b".
        let bad = dyn_a.to_term(env_b);
        assert!(env_b.is_badarg_marked());
        assert!(bad.atom_to_string().is_err());

        // `brand_raw` validates nothing, so the same raw identity word does
        // alias the atom at that numeric slot: immediates are only valid when
        // their dynamic ids are valid in this VM.
        let aliased = env_b.brand_raw(RawWord::atom(dyn_a.as_u32()));
        assert_eq!(aliased.atom_to_string().unwrap(), "decoy_in_b");
    });
}

#[test]
fn invoke_rustler_nif_catches_panicking_error_encoders() {
    use dreamvm_core_bif::nif_rustler_bridge::invoke_rustler_nif_with_exception;

    struct PanickingEncoder;
    impl Encoder for PanickingEncoder {
        fn encode<'a>(&self, _env: Env<'a>) -> NifTerm<'a> {
            panic!("boom inside error encoder");
        }
    }

    fn err_term_panic<'a>(_env: Env<'a>, _args: &[NifTerm<'a>]) -> NifResult<NifTerm<'a>> {
        Err(NifError::Term(Box::new(PanickingEncoder)))
    }
    fn raise_term_panic<'a>(_env: Env<'a>, _args: &[NifTerm<'a>]) -> NifResult<NifTerm<'a>> {
        Err(NifError::RaiseTerm(Box::new(PanickingEncoder)))
    }

    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(64, 32);
    for nif_fn in [
        err_term_panic as for<'a> fn(Env<'a>, &[NifTerm<'a>]) -> NifResult<NifTerm<'a>>,
        raise_term_panic,
    ] {
        let mut raised = None;
        let (ret, _) = owner
            .with_bif_ctx(|ctx| {
                invoke_rustler_nif_with_exception(
                    ctx,
                    &atoms,
                    ResourceTableRef::None,
                    None,
                    &[],
                    &mut raised,
                    nif_fn,
                )
                .into_result()
                .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
            })
            .unwrap();
        assert_eq!(ret, Err(BifErr::BadArg));
        let raised_atom = raised
            .and_then(RawWord::as_atom)
            .expect("nif_panicked atom");
        assert_eq!(
            atoms.get_str(raised_atom, |s| s == "nif_panicked"),
            Some(true)
        );
    }
}

#[test]
fn nif_hash_phash2_matches_heap_portable_hash_for_high_bit_refs_and_handles() {
    use dreamvm_core_heap::cold_resources::{
        ColdHandleId, ColdKind, alloc_untracked_cold_handle_in_heap,
    };
    use dreamvm_core_heap::portable_hash::phash2_turn_read;

    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(128, 32);
    let ((high_ref, high_handle, nif_ref_hash, nif_handle_hash), _) = owner
        .with_bif_ctx(|ctx| {
            // Local ref with bits above the 18-bit first reference number set.
            let high_ref = ctx.heap.alloc_local_ref((1u64 << 20) | 42);
            // Cold handle with slot_idx >= MAX_REFERENCE (1 << 18).
            let high_handle = alloc_untracked_cold_handle_in_heap(
                &mut ctx.heap,
                ColdHandleId {
                    kind: ColdKind::Resource,
                    slot_idx: (1u32 << 20) | 7,
                    generation: 3,
                },
            );
            let (nif_ref_hash, nif_handle_hash) =
                with_nif_env(ctx, &atoms, ResourceTableRef::None, None, |env| {
                    let ref_term = env.brand_raw(high_ref);
                    let handle_term = env.brand_raw(high_handle);
                    (
                        ref_term.hash_phash2().unwrap(),
                        handle_term.hash_phash2().unwrap(),
                    )
                });
            (high_ref, high_handle, nif_ref_hash, nif_handle_hash)
        })
        .unwrap();

    let expected_ref = owner
        .with_turn_read(high_ref, |read, w| {
            phash2_turn_read(read, &atoms, w.raw()).unwrap()
        })
        .unwrap();
    let expected_handle = owner
        .with_turn_read(high_handle, |read, w| {
            phash2_turn_read(read, &atoms, w.raw()).unwrap()
        })
        .unwrap();
    assert_eq!(nif_ref_hash, expected_ref);
    assert_eq!(nif_handle_hash, expected_handle);
}

#[test]
fn cross_table_copy_rebuilds_flatmap_hamt_and_ext_fun_identities() {
    let atoms_a = Arc::new(AtomTable::with_bootstrap());
    let atoms_b = Arc::new(AtomTable::with_bootstrap());

    // Table A assigns z_key < a_key; Table B assigns a_key < z_key (reversed AtomId order!).
    let za = atoms_a.intern("remap_z_key");
    let aa = atoms_a.intern("remap_a_key");
    assert!(za < aa);

    let _ = atoms_b.intern("remap_decoy_b1");
    let _ = atoms_b.intern("remap_decoy_b2");
    let ab = atoms_b.intern("remap_a_key");
    let zb = atoms_b.intern("remap_z_key");
    assert!(ab < zb);

    // Diverge module/function atom IDs for alloc_ext_fun across tables too.
    let _ = atoms_a.intern("remap_mod");
    let _ = atoms_a.intern("remap_fun");
    let _ = atoms_b.intern("remap_decoy_b3");
    let _ = atoms_b.intern("remap_fun");
    let _ = atoms_b.intern("remap_mod");

    // Pre-seed reversed-order HAMT keys in table B so all 40 keys get different IDs.
    for i in (0..40).rev() {
        let _ = atoms_b.intern(&format!("remap_hamt_k_{i:02}"));
    }

    let mut arena_a = OwnedEnv::with_atoms(Arc::clone(&atoms_a));
    let mut arena_b = OwnedEnv::with_atoms(Arc::clone(&atoms_b));

    let (saved_flat, saved_hamt, saved_fun) = arena_a.run(|env_a| {
        // 1. Reversed-AtomId FlatMap
        let mut flat = HashMap::new();
        flat.insert(NifAtom::from_table(&atoms_a, za), 10i64);
        flat.insert(NifAtom::from_table(&atoms_a, aa), 20i64);
        let flat_t = flat.encode(env_a);

        // 2. >32-key HAMT with dynamic atom keys
        let mut hamt = HashMap::new();
        for i in 0..40 {
            let k = env_a.intern_atom(&format!("remap_hamt_k_{i:02}")).unwrap();
            hamt.insert(k, i as i64 * 7);
        }
        let hamt_t = hamt.encode(env_a);

        // 3. External fun with dynamic module & function atoms
        let fun_t = env_a.alloc_ext_fun("remap_mod", "remap_fun", 2).unwrap();

        (
            arena_b.save(flat_t).unwrap(),
            arena_b.save(hamt_t).unwrap(),
            arena_b.save(fun_t).unwrap(),
        )
    });

    arena_b.run(|env_b| {
        // Reversed-AtomId FlatMap must match a natively constructed FlatMap in table B.
        let loaded_flat = env_b.load(&saved_flat).unwrap();
        let mut native_flat = HashMap::new();
        native_flat.insert(NifAtom::from_table(&atoms_b, zb), 10i64);
        native_flat.insert(NifAtom::from_table(&atoms_b, ab), 20i64);
        let native_flat_t = native_flat.encode(env_b);
        assert!(
            loaded_flat.eq_exact(native_flat_t),
            "remapped FlatMap must satisfy exact equality with native FlatMap in destination table"
        );
        assert_eq!(
            loaded_flat
                .map_get(NifAtom::from_table(&atoms_b, zb))
                .unwrap()
                .decode::<i64>()
                .unwrap(),
            10
        );
        assert_eq!(
            loaded_flat
                .map_get(NifAtom::from_table(&atoms_b, ab))
                .unwrap()
                .decode::<i64>()
                .unwrap(),
            20
        );

        // >32-key HAMT must find every key under table B's atom IDs / hashes.
        let loaded_hamt = env_b.load(&saved_hamt).unwrap();
        assert_eq!(loaded_hamt.map_size().unwrap(), 40);
        for i in 0..40 {
            let k_b = env_b.intern_atom(&format!("remap_hamt_k_{i:02}")).unwrap();
            let v: i64 = loaded_hamt
                .map_get(k_b)
                .unwrap_or_else(|_| panic!("HAMT missing remapped key remap_hamt_k_{i:02}"))
                .decode()
                .unwrap();
            assert_eq!(v, i as i64 * 7);
        }

        // External fun must carry table B's module and function atom IDs.
        let loaded_fun = env_b.load(&saved_fun).unwrap();
        let native_fun = env_b.alloc_ext_fun("remap_mod", "remap_fun", 2).unwrap();
        assert!(
            loaded_fun.eq_exact(native_fun),
            "remapped external fun must equal natively constructed fun in destination table"
        );
        assert_eq!(
            loaded_fun.hash_phash2().unwrap(),
            native_fun.hash_phash2().unwrap()
        );
    });

    // 4. Native record packed `(mod_atom, rec_atom)` header word + field keys tuple remapped across tables.
    let mod_a = atoms_a.intern("remap_rec_mod");
    let rec_a = atoms_a.intern("remap_rec_name");
    let fld_a = atoms_a.intern("remap_rec_field");
    let _ = atoms_b.intern("remap_rec_decoy");
    let rec_b = atoms_b.intern("remap_rec_name");
    let mod_b = atoms_b.intern("remap_rec_mod");
    let fld_b = atoms_b.intern("remap_rec_field");
    assert_ne!(mod_a, mod_b);
    assert_ne!(rec_a, rec_b);
    assert_ne!(fld_a, fld_b);

    let saved_rec = arena_a.run(|env_a| {
        let mut src_owner = RegionOwner::with_capacity(64, 16);
        let (rec_slab, _) = src_owner
            .with_heap_mut(|heap| {
                use dreamvm_core_word::{SPACE_YOUNG, TAG_BOXED};
                let keys = heap.alloc_tuple(&[RawWord::atom(fld_a)]);
                let base = heap.young_top;
                heap.young[base] = RawWord::native_rec_header(1, true);
                heap.young[base + 1] = RawWord(((mod_a as u64) << 32) | (rec_a as u64));
                heap.young[base + 2] = keys;
                heap.young[base + 3] = RawWord::small(77);
                heap.young_top = base + 4;
                let rec = RawWord::direct(TAG_BOXED, SPACE_YOUNG, base);
                dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab::from_heap(heap, rec)
                    .unwrap()
            })
            .unwrap();
        let rec_in_a = rec_slab.copy_into_env(env_a).unwrap();
        arena_b.save(rec_in_a).unwrap()
    });

    arena_b.run(|env_b| {
        let loaded_rec = env_b.load(&saved_rec).unwrap();
        let mut dst_owner = RegionOwner::with_capacity(64, 16);
        let (native_slab, _) = dst_owner
            .with_heap_mut(|heap| {
                use dreamvm_core_word::{SPACE_YOUNG, TAG_BOXED};
                let keys = heap.alloc_tuple(&[RawWord::atom(fld_b)]);
                let base = heap.young_top;
                heap.young[base] = RawWord::native_rec_header(1, true);
                heap.young[base + 1] = RawWord(((mod_b as u64) << 32) | (rec_b as u64));
                heap.young[base + 2] = keys;
                heap.young[base + 3] = RawWord::small(77);
                heap.young_top = base + 4;
                let rec = RawWord::direct(TAG_BOXED, SPACE_YOUNG, base);
                dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab::from_heap(heap, rec)
                    .unwrap()
            })
            .unwrap();
        let native_rec = native_slab.copy_into_env(env_b).unwrap();
        assert!(
            loaded_rec.eq_exact(native_rec),
            "remapped native record must match natively built record in destination table"
        );
    });
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "bootstrap atom IDs")]
fn nif_atom_from_raw_id_rejects_dynamic_id_in_debug() {
    let _ = NifAtom::from_raw_id(dreamvm_core_word::BOOTSTRAP_ATOMS.len() as u32 + 1);
}

#[test]
fn nif_atom_from_table_enforces_table_ownership() {
    let atoms_a = Arc::new(AtomTable::with_bootstrap());
    let atoms_b = Arc::new(AtomTable::with_bootstrap());
    let dyn_a_id = atoms_a.intern("table_owned_a");
    let _ = atoms_b.intern("table_decoy_b");
    let atom_a = NifAtom::from_table(&atoms_a, dyn_a_id);

    let mut arena_b = OwnedEnv::with_atoms(Arc::clone(&atoms_b));
    arena_b.run(|env_b| {
        let bad = atom_a.to_term(env_b);
        assert!(env_b.is_badarg_marked());
        assert!(bad.atom_to_string().is_err());
    });
}

#[test]
fn with_nif_env_preserves_sideband_state_and_existing_atom_uses_lookup() {
    use dreamvm_core_bif::nif_rustler_bridge::{NifTerm, ResourceTableRef, with_nif_env};
    use dreamvm_core_heap::literal_pool::LiteralPool;

    let atoms = AtomTable::with_bootstrap();
    let existing_id = atoms.intern("nif_existing_lookup_probe");
    let pool = LiteralPool::new();
    let mut owner = RegionOwner::with_literals(256, 64, pool.snapshot());
    owner.old_top = 4;
    let upgraded_snap = {
        pool.insert(2, Arc::from([]), |_, dst| {
            dst[0] = RawWord::small(1);
            dst[1] = RawWord::small(2);
        });
        pool.publish()
    };

    let ((), _) = owner
        .with_bif_ctx(|ctx| {
            ctx.heap.write_old_word(3, RawWord::small(42));
            ctx.heap.request_literals(&upgraded_snap);
            with_nif_env(ctx, &atoms, ResourceTableRef::None, None, |env| {
                // `existing_atom` resolves via `AtomTable::lookup` without scanning.
                let hit = env
                    .existing_atom("nif_existing_lookup_probe")
                    .expect("existing atom found");
                assert_eq!(hit.to_term(env).raw(), RawWord::atom(existing_id));
                assert!(env.existing_atom("nif_nonexistent_lookup_probe").is_none());

                // Large map duplicate rejection (> 32 keys) via O(N) hash check.
                let mut ks: Vec<NifTerm<'_>> = (0..40i64).map(|i| i.encode(env)).collect();
                let mut vs: Vec<NifTerm<'_>> = (0..40i64).map(|i| (i * 2).encode(env)).collect();
                let m = NifTerm::map_from_arrays(env, &ks, &vs).unwrap();
                assert_eq!(m.map_size().unwrap(), 40);

                ks.push(17i64.encode(env));
                vs.push(999i64.encode(env));
                assert!(NifTerm::map_from_arrays(env, &ks, &vs).is_err());
            });
            assert_eq!(
                ctx.heap.old_writes.as_deref(),
                Some(&[(3usize, RawWord::small(42))][..]),
                "with_nif_env must preserve ctx.heap.old_writes"
            );
            assert!(
                ctx.heap.lit_upgrade.is_some(),
                "with_nif_env must preserve ctx.heap.lit_upgrade"
            );
        })
        .unwrap();
}

#[test]
fn nif_phash2_of_unaligned_sub_bitstrings_matches_otp() {
    let erl_out = run_erl(
        r#"
        Small = <<"abcdef">>,
        Large = list_to_binary(lists:seq(0, 199)),
        <<_:3, A:21/bitstring, _/bitstring>> = Small,
        <<_:5, B:16/bitstring, _/bitstring>> = Small,
        <<_:7, C:1000/bitstring, _/bitstring>> = Large,
        io:format("~w~n", [[erlang:phash2(X) || X <- [A, B, C]]]).
        "#,
    );
    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(256, 64);
    let (hashes, _) = owner
        .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
            let small = OwnedNifBinary::from_slice(b"abcdef").unwrap().release(env);
            let large_bytes: Vec<u8> = (0..200u8).collect();
            let large = OwnedNifBinary::from_slice(&large_bytes)
                .unwrap()
                .release(env);
            [
                env.alloc_sub_bitstring(small, 3, 21).unwrap(),
                env.alloc_sub_bitstring(small, 5, 16).unwrap(),
                env.alloc_sub_bitstring(large, 7, 1000).unwrap(),
            ]
            .map(|t| t.hash_phash2().unwrap().to_string())
            .join(",")
        })
        .unwrap();
    assert_eq!(format!("[{hashes}]"), erl_out);
}
