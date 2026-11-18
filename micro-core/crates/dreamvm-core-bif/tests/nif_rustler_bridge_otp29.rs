#![forbid(unsafe_code)]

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
use dreamvm_core_bif::{BifErr, BifRet, BifVal, RegionOwnerBifExt};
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
        .stdin(std::process::Stdio::null())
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
            let args = [BifVal::small(19), BifVal::small(23)];
            nif_add_i64_probe(ctx, &args).into_result().map(|v| v.raw())
        })
        .unwrap();
    assert!(ov.is_none());
    assert_eq!(ret_ok.unwrap().as_small(), Some(42));

    // Probe: overflow i64 -> BadArg
    let (ret_ovf, _) = owner
        .with_bif_ctx(|ctx| {
            let max_raw = dreamvm_core_heap::bigint::from_i64(&mut ctx.heap, i64::MAX);
            let max_w = ctx.brand_raw(max_raw);
            let args = [max_w, BifVal::small(1)];
            nif_add_i64_probe(ctx, &args).into_result().map(|v| v.raw())
        })
        .unwrap();
    assert_eq!(ret_ovf, Err(BifErr::BadArg));

    // All `NifError` variants + `badarg_marked` + `catch_unwind` panic isolation!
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
                .map(|v| v.raw())
        })
        .unwrap();
    assert_eq!(r_atom.unwrap().as_atom(), Some(atoms.intern("not_found")));

    let (r_term, _) = owner
        .with_bif_ctx(|ctx| {
            invoke_rustler_nif(ctx, &atoms, ResourceTableRef::None, &[], nif_term_ret)
                .into_result()
                .map(|v| v.raw())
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
            .map(|v| v.raw())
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
            .map(|v| v.raw())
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
                .map(|v| v.raw())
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
            .map(|v| v.raw())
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
    assert!(res.is_err());
}

fn exercise_full_codec_and_collections<'a>(env: Env<'a>, atoms: &AtomTable) {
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

    // Floats: finite vs NaN/Inf, -0.0 vs +0.0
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
    let z_key = NifAtom::from_raw_id(atoms.intern("z_alpha_rev"));
    let a_key = NifAtom::from_raw_id(atoms.intern("a_omega_rev"));
    assert!(z_key.0 < a_key.0);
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
    assert_eq!(iter_count, 48);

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

    // 6. 5,000-deep list iterative encode/decode/reverse (0 stack overflow!)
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
                // Reset `badarg_marked` check by building a fresh nested term that definitely spills!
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
    let (res_id, res_arc) = cold.alloc_resource_arc(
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
            assert!(cold.retire_handle(res_id));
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
        z_early: u32,
        a_late: u32,
    ) -> Vec<(&'static str, NifTerm<'a>)> {
        let ext_fun = env.alloc_ext_fun("erlang", "hd", 1);
        let raw_bin = [0xA0u8];
        let bin_t =
            NifBinary::from_owned(OwnedNifBinary::from_slice(&raw_bin).unwrap(), env).to_term(env);
        let bitstr_t = env.alloc_sub_bitstring(bin_t, 0, 3).unwrap();
        let mut flat_rev = HashMap::new();
        flat_rev.insert(NifAtom::from_raw_id(z_early), 1i64);
        flat_rev.insert(NifAtom::from_raw_id(a_late), 2i64);

        let mut flat_b = HashMap::new();
        flat_b.insert(NifAtom::from_raw_id(z_early), 1i64);
        flat_b.insert(NifAtom::from_raw_id(a_late), 3i64);

        vec![
            ("int_neg", (-5i64).encode(env)),
            ("bigint", (1u128 << 80).encode(env)),
            ("float", 3.5f64.encode(env)),
            ("atom_a", NifAtom::from_raw_id(a_late).to_term(env)),
            ("atom_z", NifAtom::from_raw_id(z_early).to_term(env)),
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
            let terms = build_11_ranks(env, z_early, a_late);
            verify_arena(terms);
        })
        .unwrap();

    // 2. Check in `OwnedEnv` (`DetachedArena`)
    let mut owned = OwnedEnv::with_atoms(Arc::clone(&atoms));
    owned.run(|env| {
        let terms = build_11_ranks(env, z_early, a_late);
        verify_arena(terms);
    });
}
