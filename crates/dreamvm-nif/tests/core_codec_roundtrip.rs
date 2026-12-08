#![forbid(unsafe_code)]

//! Comprehensive tests for zero-AST `BeamEncode` / `BeamDecode<'turn>` and
//! `#[derive(BeamEncode, BeamDecode)]` across `BifCtxSink`,
//! `DetachedTermSlab`, `FlatMapFieldCache`, zero-copy `RefcBin`, and
//! `TurnByteScratch` inline `HeapBin` borrows.

#![cfg(feature = "derive")]

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use dreamvm_core_bif::RegionOwnerBifExt;
use dreamvm_core_heap::binary::{alloc_binary_raw, offheap_buffer_ptr};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::hamt::{alloc_empty_hamt_raw, hamt_insert_raw};
use dreamvm_core_heap::region::{BinBacking, RegionOwner};
use dreamvm_core_word::{AtomTable, RawWord, SMALL_MAX, SMALL_MIN};
use dreamvm_nif::{
    BeamDecode, BeamEncode, BigInt, Bytes, CoreDecodeError, CoreEncodeError, FlatMapFieldCache,
    HeapMutSink, NifResource, OwnedTerm, Resource, TermSink, TurnByteScratch, TurnDecoder,
    beam_decode_struct_ic_probe, beam_encode_tuple_probe, encode_to_bif_ctx,
    encode_to_detached_slab,
};
use dreamvm_resources::core_resource::{CorePid, CoreResource};
use erly_symbols::Atom;

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
struct BorrowedPacket<'a> {
    header: &'a str,
    subheader: &'a str,
    payload: &'a [u8],
    seq: u64,
    note: Option<&'a str>,
    #[term(default)]
    retries: u32,
    #[term(byte_list)]
    flags: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
#[term(tag = "point_rec")]
struct PointRecord {
    x: i64,
    y: i64,
}

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
struct PairTuple(i32, String);

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
enum WireCommand<'a> {
    Ping,
    #[term(rename = "echo_bin")]
    Echo(&'a [u8]),
    Upsert {
        key: &'a str,
        value: i64,
        ttl: Option<u32>,
    },
    #[term(tuple)]
    Positional {
        left: i64,
        right: i64,
    },
}

struct SessionState(u64);

static SESSION_LIVE: AtomicUsize = AtomicUsize::new(0);

impl NifResource for SessionState {
    const RESOURCE_NAME: &'static str = "nif_core_codec_session_state";

    fn live_count() -> &'static AtomicUsize {
        &SESSION_LIVE
    }
}

#[test]
fn zero_copy_refc_bin_and_multi_field_inline_heap_bin_scratch_borrows() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(512, 128);

    // `> 64 B` payload -> RefcBin (must borrow zero-copy with identical buffer address!);
    // `<= 64 B` header & subheader -> inline HeapBins (pinned simultaneously via `TurnByteScratch`!).
    let large_payload: Vec<u8> = (0..180_u8).map(|i| i.wrapping_mul(3)).collect();
    let pkt = BorrowedPacket {
        header: "inline-alpha-header",
        subheader: "inline-beta-subheader",
        payload: &large_payload,
        seq: (SMALL_MAX as u64) + 99,
        note: None,
        retries: 0,
        flags: vec![1, 2, 3, 255],
    };

    let ((pkt_raw, raw_refc_bin), _) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            let encoded = pkt.encode_beam(&mut sink).expect("encode BorrowedPacket");
            let standalone_refc = alloc_binary_raw(hm, &large_payload);
            (encoded, standalone_refc)
        })
        .unwrap();

    // Verify standalone RefcBin zero-copy pointer identity!
    region
        .with_turn_read(raw_refc_bin, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let borrowed: &[u8] = dec.decode(bw).expect("decode &[u8]");
            let expected_ptr = offheap_buffer_ptr(read, bw).expect("offheap RefcBin backing");
            assert_eq!(
                borrowed.as_ptr() as usize,
                expected_ptr,
                "RefcBin > 64B must borrow zero-copy directly from OffHeapBinTable!"
            );
        })
        .unwrap();

    // Decode full struct twice to exercise both IC miss -> populate and 1-slot IC hit!
    for round in 0..2 {
        region
            .with_turn_read(pkt_raw, |read, bw| {
                let scratch = TurnByteScratch::new();
                let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
                let decoded: BorrowedPacket<'_> = dec.decode(bw).expect("decode BorrowedPacket");
                assert_eq!(decoded, pkt, "mismatch on round {round}");
            })
            .unwrap();
    }
}

#[test]
fn detached_slab_enums_hamt_fallback_and_resources() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let shared_res = Arc::new(SharedColdResourceTable::new());

    // 1. Small tuple `{ok, 42}` round-trips through a detached slab.
    let small_res: Result<i64, &str> = Ok(42);
    let small_slab =
        encode_to_detached_slab(&small_res, Arc::clone(&atoms), None).expect("encode small");
    small_slab.with_turn_read(&[], |read, bw| {
        let scratch = TurnByteScratch::new();
        let dec = TurnDecoder::new(read, &atoms, &scratch);
        let out: Result<i64, String> = dec.decode(bw).expect("decode inline Result");
        assert_eq!(out, Ok(42));
    });

    // 2. Named-map struct with an off-heap binary round-trips through a detached slab.
    let big_bytes = vec![0xAB_u8; 96];
    let cmd = WireCommand::Echo(&big_bytes);
    let slab_payload =
        encode_to_detached_slab(&cmd, Arc::clone(&atoms), None).expect("encode detached slab");
    slab_payload.with_turn_read(&[], |read, bw| {
        let scratch = TurnByteScratch::new();
        let dec = TurnDecoder::new(read, &atoms, &scratch);
        let decoded: WireCommand<'_> = dec.decode(bw).expect("decode WireCommand::Echo");
        assert_eq!(decoded, WireCommand::Echo(&big_bytes));
    });

    // 3. Test all WireCommand variants + Tuple structs + BigInt + i128/u128 + CorePid + Resources on BifCtx!
    let mut region = RegionOwner::with_capacity(2048, 256);
    let core_res = CoreResource::new(SessionState(8888));
    let legacy_res = Resource::new(SessionState(9999));

    let ((cmd_words, rec_w, pair_w, nums_w, res_pair_w), _) = region
        .with_bif_ctx(|ctx| {
            let c0 = encode_to_bif_ctx(&WireCommand::Ping, ctx, &atoms)
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let c1 = encode_to_bif_ctx(
                &WireCommand::Upsert {
                    key: "alpha",
                    value: -77,
                    ttl: Some(60),
                },
                ctx,
                &atoms,
            )
            .unwrap()
            .raw(dreamvm_core_bif::BIF_RAW);
            let c2 = encode_to_bif_ctx(
                &WireCommand::Positional {
                    left: 10,
                    right: 20,
                },
                ctx,
                &atoms,
            )
            .unwrap()
            .raw(dreamvm_core_bif::BIF_RAW);
            let rec = encode_to_bif_ctx(&PointRecord { x: -5, y: 9 }, ctx, &atoms)
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let pair = encode_to_bif_ctx(&PairTuple(7, "seven".to_owned()), ctx, &atoms)
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
            let big = BigInt::from(i128::MAX) * BigInt::from(19_i32);
            let nums = encode_to_bif_ctx(
                &(
                    SMALL_MIN - 1,
                    (SMALL_MAX as u64) + 55,
                    i128::MIN,
                    u128::MAX,
                    big.clone(),
                    3.25_f64,
                    Atom::known("codec_atom"),
                    CorePid::new(12, 3),
                    Bytes::from(vec![9_u8, 8, 7]),
                ),
                ctx,
                &atoms,
            )
            .unwrap()
            .raw(dreamvm_core_bif::BIF_RAW);
            let _probe_tuple = beam_encode_tuple_probe(ctx, &atoms, 11, 22);

            let mut res_sink =
                dreamvm_nif::BifCtxSink::new(ctx, &atoms).with_shared_cold_table(&shared_res);
            let res_pair = (core_res.clone(), legacy_res.clone())
                .encode_beam(&mut res_sink)
                .expect("encode resource pair");
            ([c0, c1, c2], rec, pair, (nums, big), res_pair)
        })
        .unwrap();

    region
        .with_turn_read(cmd_words[1], |read, bw1| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch)
                .with_shared_cold_table(&shared_res)
                .with_vm_atom_domain(99);
            assert_eq!(
                dec.decode::<WireCommand<'_>>(
                    dreamvm_core_word::BrandWord::from_raw_unchecked_brand(cmd_words[0])
                )
                .unwrap(),
                WireCommand::Ping
            );
            assert_eq!(
                dec.decode::<WireCommand<'_>>(bw1).unwrap(),
                WireCommand::Upsert {
                    key: "alpha",
                    value: -77,
                    ttl: Some(60),
                }
            );
            assert_eq!(
                dec.decode::<WireCommand<'_>>(
                    dreamvm_core_word::BrandWord::from_raw_unchecked_brand(cmd_words[2])
                )
                .unwrap(),
                WireCommand::Positional {
                    left: 10,
                    right: 20,
                }
            );
            assert_eq!(
                dec.decode::<PointRecord>(dreamvm_core_word::BrandWord::from_raw_unchecked_brand(
                    rec_w
                ))
                .unwrap(),
                PointRecord { x: -5, y: 9 }
            );
            assert_eq!(
                dec.decode::<PairTuple>(dreamvm_core_word::BrandWord::from_raw_unchecked_brand(
                    pair_w
                ))
                .unwrap(),
                PairTuple(7, "seven".to_owned())
            );
            let (i64_v, u64_v, i128_v, u128_v, big_v, f_v, atom_v, pid_v, bytes_v): (
                i64,
                u64,
                i128,
                u128,
                BigInt,
                f64,
                Atom,
                CorePid,
                Bytes,
            ) = dec
                .decode(dreamvm_core_word::BrandWord::from_raw_unchecked_brand(
                    nums_w.0,
                ))
                .unwrap();
            assert_eq!(i64_v, SMALL_MIN - 1);
            assert_eq!(u64_v, (SMALL_MAX as u64) + 55);
            assert_eq!(i128_v, i128::MIN);
            assert_eq!(u128_v, u128::MAX);
            assert_eq!(big_v, nums_w.1);
            assert_eq!(f_v, 3.25_f64);
            assert_eq!(atom_v, Atom::known("codec_atom"));
            assert_eq!(pid_v, CorePid::new(12, 3));
            assert_eq!(bytes_v.as_slice(), &[9, 8, 7]);

            let (r1, r2): (CoreResource<SessionState>, Resource<SessionState>) = dec
                .decode(dreamvm_core_word::BrandWord::from_raw_unchecked_brand(
                    res_pair_w,
                ))
                .unwrap();
            assert_eq!(r1.with_value(|s| s.0), Ok(8888));
            assert_eq!(r2.with_value(|s| s.0), Ok(9999));
        })
        .unwrap();

    // 4. Verify `FlatMapFieldCache` falls back seamlessly on >= 33-key HAMT maps AND
    //    never interns unknown atoms when decoding untrusted maps!
    #[derive(Debug, PartialEq, Eq, BeamDecode)]
    struct SparseTarget {
        present_key: i64,
        never_interned_optional: Option<i64>,
    }

    let atom_count_before = atoms.with_read_slice(|s| s.len());
    let present_atom = atoms.intern("present_key");
    let (hamt_raw, _) = region
        .with_heap_mut(|hm| {
            let mut m = alloc_empty_hamt_raw(hm);
            for idx in 0..40_u32 {
                let k = RawWord::atom(atoms.intern(&format!("extra_k_{idx}")));
                m = hamt_insert_raw(hm, None, m, k, RawWord::small(i64::from(idx))).unwrap();
            }
            hamt_insert_raw(
                hm,
                None,
                m,
                RawWord::atom(present_atom),
                RawWord::small(1337),
            )
            .unwrap()
        })
        .unwrap();
    let atom_count_after_setup = atoms.with_read_slice(|s| s.len());
    assert!(atom_count_after_setup > atom_count_before);

    region
        .with_turn_read(hamt_raw, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch);
            let ic = FlatMapFieldCache::new();
            assert_eq!(
                beam_decode_struct_ic_probe(&dec, bw, present_atom, &ic),
                Some(1337)
            );
            let parsed: SparseTarget = dec.decode(bw).expect("HAMT >= 33 keys decode");
            assert_eq!(
                parsed,
                SparseTarget {
                    present_key: 1337,
                    never_interned_optional: None,
                }
            );
        })
        .unwrap();

    // `never_interned_optional` MUST NOT have been interned into `AtomTable`!
    assert_eq!(atoms.with_read_slice(|s| s.len()), atom_count_after_setup);

    // 5. Map collections (`HashMap` & `BTreeMap`) + error cases.
    let mut btree = BTreeMap::new();
    btree.insert("a".to_owned(), 1_i32);
    btree.insert("b".to_owned(), 2_i32);
    let mut hmap = HashMap::new();
    hmap.insert(10_i64, "ten".to_owned());
    let ((bt_raw, hm_raw), _) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            (
                btree.encode_beam(&mut sink).unwrap(),
                hmap.encode_beam(&mut sink).unwrap(),
            )
        })
        .unwrap();
    region
        .with_turn_read(bt_raw, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch);
            assert_eq!(dec.decode::<BTreeMap<String, i32>>(bw).unwrap(), btree);
            assert_eq!(
                dec.decode::<HashMap<i64, String>>(
                    dreamvm_core_word::BrandWord::from_raw_unchecked_brand(hm_raw)
                )
                .unwrap(),
                hmap
            );
            assert_eq!(
                dec.decode::<u8>(dreamvm_core_word::BrandWord::small(300))
                    .unwrap_err(),
                CoreDecodeError::OutOfRange { target: "u8" }
            );
        })
        .unwrap();
}

#[test]
fn result_payload_decode_error_records_tuple_index() {
    // `{ok, nope}` into `Result<u64, String>`: the failing payload sits at
    // tuple index 1, and a detailed decode must locate it.
    let term =
        OwnedTerm::encode(&(Atom::known("ok"), Atom::known("nope"))).expect("encode {ok, nope}");
    let failure = term
        .decode_detailed::<Result<u64, String>>()
        .expect_err("payload shape mismatch");
    assert_eq!(failure.path(), "[1]");
    assert_eq!(failure.observed, "atom 'nope'");
    assert_eq!(
        failure.error,
        CoreDecodeError::WrongType {
            expected: "u64",
            actual: "atom",
        }
    );
    // The retained term still fallback-decodes at the boundary.
    let raw: (Atom, Atom) = failure.fallback_decode().expect("fallback decode");
    assert_eq!(raw.0, Atom::known("ok"));
    assert_eq!(raw.1, Atom::known("nope"));
}

#[test]
fn fixed_array_decode_bounds_element_work_by_extent() {
    // `[1, 2, x]` into `[u64; 2]` decodes at most 2 elements and diagnoses the
    // length mismatch without decoding `x`, while `[1, 2, 3 | 9]` preserves
    // improper-list precedence and `[x]` preserves `[0]` element diagnostics.
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut region = RegionOwner::with_capacity(128, 8);
    let (overlong, improper, bad_first) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            let x = sink.intern_atom_str("x")?;
            let three = sink.write_cons(x, RawWord::nil())?;
            let two = sink.write_cons(RawWord::small(2), three)?;
            let overlong = sink.write_cons(RawWord::small(1), two)?;

            let imp3 = sink.write_cons(RawWord::small(3), RawWord::small(9))?;
            let imp2 = sink.write_cons(RawWord::small(2), imp3)?;
            let improper = sink.write_cons(RawWord::small(1), imp2)?;

            let bad_first = sink.write_cons(x, RawWord::nil())?;
            Ok::<_, dreamvm_nif::CoreEncodeError>((overlong, improper, bad_first))
        })
        .unwrap()
        .0
        .expect("build fixed-array test lists");
    region
        .with_turn_read(overlong, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch);
            assert_eq!(
                dec.decode::<[u64; 2]>(bw).unwrap_err(),
                CoreDecodeError::WrongType {
                    expected: "fixed-length list",
                    actual: "list of different length",
                }
            );
            assert_eq!(
                dec.decode::<[u64; 2]>(dreamvm_core_word::BrandWord::from_raw_unchecked_brand(
                    improper
                ))
                .unwrap_err(),
                CoreDecodeError::WrongType {
                    expected: "proper list",
                    actual: "integer",
                }
            );
            assert_eq!(
                dec.decode::<[u64; 2]>(dreamvm_core_word::BrandWord::from_raw_unchecked_brand(
                    bad_first
                ))
                .unwrap_err(),
                CoreDecodeError::WrongType {
                    expected: "u64",
                    actual: "atom",
                }
            );
            assert_eq!(
                dec.decode::<[u64; 2]>(dreamvm_core_word::BrandWord::from_raw_unchecked_brand(
                    RawWord::small(7)
                ))
                .unwrap_err(),
                CoreDecodeError::WrongType {
                    expected: "proper list",
                    actual: "integer",
                }
            );
        })
        .unwrap();
}

#[test]
fn detached_copies_share_exact_refc_backing() {
    // Decoding a >64 B refc-binary root into an `OwnedTerm` and re-encoding it
    // across atom tables must reuse the source `Arc` backing in both detached
    // copies instead of re-copying the bytes into a fresh `TrackedBinBox`.
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let large: Vec<u8> = (0..200_u8).map(|i| i.wrapping_mul(7)).collect();
    let mut region = RegionOwner::with_capacity(512, 8);
    let bin = region
        .with_heap_mut(|hm| alloc_binary_raw(hm, &large))
        .unwrap()
        .0;
    let src_arc = region
        .bins
        .slots
        .iter()
        .find_map(|slot| match slot.backing.as_ref()? {
            BinBacking::Shared(arc) => Some(Arc::clone(arc)),
            BinBacking::Writable(_) => None,
        })
        .expect("alloc_binary_raw >64B backs a shared refc bin");

    let decoded: OwnedTerm = region
        .with_turn_read(bin, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_arcs(&atoms, None, None);
            dec.decode(bw)
        })
        .unwrap()
        .expect("decode binary root into OwnedTerm");

    let other_atoms = Arc::new(AtomTable::with_bootstrap());
    let reslab =
        encode_to_detached_slab(&decoded, other_atoms, None).expect("re-encode across atom tables");
    let shared = reslab
        .bins
        .slots
        .iter()
        .find_map(|slot| match slot.backing.as_ref()? {
            BinBacking::Shared(arc) => Some(Arc::clone(arc)),
            BinBacking::Writable(_) => None,
        })
        .expect("re-encoded slab retains the refc bin");
    assert_eq!(shared.as_ref().as_ref(), &large[..]);
    assert!(
        Arc::ptr_eq(&shared, &src_arc),
        "exact refc backing must be shared across detached copies, not re-copied"
    );
}

#[test]
fn unit_encodes_as_empty_tuple_matching_sdk_contract() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut region = RegionOwner::with_capacity(64, 8);
    let encoded = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            ().encode_beam(&mut sink)
        })
        .unwrap()
        .0
        .expect("encode unit");
    assert_eq!(encoded, RawWord::EMPTY_TUPLE);

    let owned = OwnedTerm::encode(&()).expect("encode unit to OwnedTerm");
    assert_eq!(owned.as_atom(), None);
    let (): () = owned.decode().expect("decode unit from empty tuple");

    region
        .with_turn_read(encoded, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch);
            assert_eq!(dec.decode::<()>(bw).unwrap(), ());
            assert_eq!(
                dec.decode::<()>(dreamvm_core_word::BrandWord::from_raw_unchecked_brand(
                    RawWord::atom(dreamvm_core_word::ATOM_OK)
                ))
                .unwrap(),
                ()
            );
        })
        .unwrap();
}

/// What a failed placement must leave untouched in the destination heap.
fn placement_state(owner: &RegionOwner) -> (usize, usize, usize, usize) {
    (
        owner.young_top,
        owner.bins.slots.len(),
        owner.bin_vheap_young,
        owner.cold.len(),
    )
}

#[test]
fn malformed_detached_slab_leaves_destination_heap_unchanged() {
    use dreamvm_core_word::{HDR_REFC_BIN, HDR_SUBTAG_MASK, TAG_HEADER, TAG_MASK};
    use dreamvm_nif::copy_detached_slab_into_heap;

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let shared_res = Arc::new(SharedColdResourceTable::new());
    let value = (
        CoreResource::new(SessionState(7)),
        Bytes::from(vec![0x5A_u8; 100]),
    );
    let encode = || {
        encode_to_detached_slab(&value, Arc::clone(&atoms), Some(Arc::clone(&shared_res)))
            .expect("encode slab")
    };
    let refc_header = |words: &[RawWord]| {
        words
            .iter()
            .position(|w| (w.0 & TAG_MASK) == TAG_HEADER && (w.0 & HDR_SUBTAG_MASK) == HDR_REFC_BIN)
            .expect("slab holds a refc binary")
    };

    // An unknown binary slot is found only after every word is placed.
    let mut bad_slot = encode();
    assert!(!bad_slot.cold_refs.is_empty(), "slab carries the resource");
    let at = refc_header(&bad_slot.words);
    bad_slot.words[at + 1] = RawWord(9_999);

    // A trailing float header whose body word is missing: its traced range
    // is empty, so only the whole-extent check catches it.
    let mut truncated = encode();
    truncated.words.push(RawWord::float_header());

    // Young capacity 1024 places into young space; capacity 2 into overflow.
    for capacity in [1024, 2] {
        for slab in [&bad_slot, &truncated] {
            let mut owner = RegionOwner::with_capacity(capacity, 0);
            let before = placement_state(&owner);
            let (res, overflow) = owner
                .with_heap_mut(|h| copy_detached_slab_into_heap(slab, h))
                .expect("heap scope");
            assert!(res.is_err(), "malformed slab is refused");
            assert!(overflow.is_none(), "refused placement leaves no overflow");
            assert_eq!(placement_state(&owner), before);
        }

        let mut owner = RegionOwner::with_capacity(capacity, 0);
        let before = placement_state(&owner);
        let (res, _) = owner
            .with_heap_mut(|h| copy_detached_slab_into_heap(&encode(), h))
            .expect("heap scope");
        res.expect("well-formed slab is placed");
        let after = placement_state(&owner);
        assert_eq!(after.1, before.1 + 1, "binary backing registered");
        assert!(after.2 > before.2, "binary bytes accounted");
        assert!(after.3 > before.3, "resource custody taken");
    }
}

/// `bytes` shifted right by one bit inside a buffer one byte longer, the root
/// binary under `<<_:1, B:Len/binary, _:7>>`.
fn shifted_by_one_bit(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![0_u8; bytes.len() + 1];
    for (i, &b) in bytes.iter().enumerate() {
        out[i] |= b >> 1;
        out[i + 1] |= b << 7;
    }
    out
}

#[test]
fn whole_byte_binary_at_a_bit_offset_decodes_as_bytes_and_text() {
    use dreamvm_core_heap::binary::alloc_sub_bin_raw;

    let atoms = AtomTable::with_bootstrap();
    // Inline heap binary and off-heap refc binary roots.
    for text in ["abc".to_owned(), "z".repeat(100)] {
        let mut region = RegionOwner::with_capacity(1024, 0);
        let (sub, _) = region
            .with_heap_mut(|hm| {
                let root = alloc_binary_raw(hm, &shifted_by_one_bit(text.as_bytes()));
                alloc_sub_bin_raw(hm, 0, 1, root, 0, text.len()).expect("sub-binary")
            })
            .expect("heap scope");
        region
            .with_turn_read(sub, |read, bw| {
                let scratch = TurnByteScratch::new();
                let dec = TurnDecoder::new(read, &atoms, &scratch);
                assert_eq!(dec.decode::<String>(bw).expect("String"), text);
                assert_eq!(
                    dec.decode::<Bytes>(bw).expect("Bytes").as_slice(),
                    text.as_bytes()
                );
                assert_eq!(dec.decode::<&[u8]>(bw).expect("&[u8]"), text.as_bytes());
                assert_eq!(dec.decode::<&str>(bw).expect("&str"), text);
            })
            .expect("turn read");
    }
}

#[test]
fn flatmap_field_lookup_reports_missing_key_storage_instead_of_absence() {
    use dreamvm_core_heap::flatmap::alloc_flatmap_with_descriptor_raw;
    use dreamvm_core_word::{SPACE_YOUNG, TAG_TUPLE};

    let atoms = AtomTable::with_bootstrap();
    let field = atoms.intern("field");
    let mut region = RegionOwner::with_capacity(64, 0);
    // A two-entry flatmap whose key tuple header is the last young word, so the
    // tuple's keys lie past the allocated heap.
    let (map_raw, _) = region
        .with_heap_mut(|hm| {
            let kt_idx = hm.young_top + 4;
            let kt = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, kt_idx);
            let vals = [RawWord::small(1), RawWord::small(2)];
            let map = alloc_flatmap_with_descriptor_raw(hm, 0, kt, &vals).unwrap();
            assert_eq!(hm.young_top, kt_idx);
            hm.young[kt_idx] = RawWord::tuple_header(2);
            hm.young_top = kt_idx + 1;
            map
        })
        .unwrap();

    region
        .with_turn_read(map_raw, |read, bw| {
            let ic = FlatMapFieldCache::new();
            assert_eq!(
                ic.get_atom_field(read, bw, field),
                Err(CoreDecodeError::WrongType {
                    expected: "map",
                    actual: "truncated flatmap",
                })
            );
        })
        .unwrap();
}

#[test]
fn native_record_refuses_mismatched_field_and_value_counts() {
    let atoms = AtomTable::with_bootstrap();
    let module = atoms.intern("shapes");
    let name = atoms.intern("point");
    let fields = [atoms.intern("x"), atoms.intern("y")];
    let mut region = RegionOwner::with_capacity(64, 0);
    region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            assert_eq!(
                sink.write_native_record(module, name, true, &fields, &[RawWord::small(1)]),
                Err(CoreEncodeError::SystemLimit)
            );
            assert!(
                sink.write_native_record(
                    module,
                    name,
                    true,
                    &fields,
                    &[RawWord::small(1), RawWord::small(2)],
                )
                .is_ok()
            );
        })
        .unwrap();
}

#[test]
fn map_pairs_refuse_exactly_equal_keys_in_flat_and_large_maps() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(4096, 0);
    region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            for len in [3_i64, 40] {
                let mut pairs: Vec<(RawWord, RawWord)> = (0..len)
                    .map(|i| (RawWord::small(i), RawWord::small(i * 10)))
                    .collect();
                assert!(sink.write_map_pairs(&pairs).is_ok(), "{len} distinct keys");
                // `1` and `1.0` compare equal but not exactly equal, so both may be keys.
                let float_one = sink.write_f64(1.0).unwrap();
                pairs.push((float_one, RawWord::small(0)));
                assert!(sink.write_map_pairs(&pairs).is_ok(), "{len} keys plus 1.0");
                pairs.push((RawWord::small(len - 1), RawWord::small(0)));
                assert_eq!(
                    sink.write_map_pairs(&pairs),
                    Err(CoreEncodeError::MapDuplicateKey),
                    "{len} keys plus a duplicate"
                );
            }
        })
        .unwrap();
}

#[test]
fn byte_scratch_keeps_every_pin_distinct_and_borrowed_across_page_growth() {
    let scratch = TurnByteScratch::new();
    // Thousands of pins cross many page boundaries in both the inline (<= 64 B)
    // and the large chain; each pin must get its own slot and keep its bytes.
    let inputs: Vec<Vec<u8>> = (0..5000_u32)
        .map(|i| {
            let len = if i % 3 == 0 {
                65 + (i as usize % 40)
            } else {
                1 + (i as usize % 64)
            };
            let tag = i.to_le_bytes();
            (0..len).map(|j| tag[j % 4] ^ (j as u8)).collect()
        })
        .collect();
    let pinned: Vec<&[u8]> = inputs.iter().map(|b| scratch.pin_inline(b)).collect();
    for (input, pin) in inputs.iter().zip(&pinned) {
        assert_eq!(*pin, input.as_slice());
    }
}

/// A map written through a sink is keyed by `=:=` as BEAM code reads it: a loaded
/// fun and its decoded copy are one key and the map finds either by the other,
/// references are one key whatever id count they carry, and decoded funs that
/// differ only in their unique hash are distinct keys.
#[test]
fn map_pairs_key_by_exact_equality_with_the_vm_fun_table() {
    use dreamvm_core_heap::flatmap::flatmap_or_hamt_get_in_heap;
    use dreamvm_core_word::erly_bridge::external_ref_words;
    use dreamvm_core_word::{
        CLOSURE_FLAG_HAS_MOD_ID, FunIdentity, FunIdentityTable, FunLambda, NodeSlot, SPACE_YOUNG,
        TAG_BOXED,
    };
    use dreamvm_nif::CoreEncodeError;

    const MD5: [u8; 16] = [0x3C; 16];
    let atoms = AtomTable::with_bootstrap();
    let module = atoms.intern("nif_map_probe");
    let funs = Arc::new(FunIdentityTable::default());
    funs.record(
        1,
        FunIdentity {
            module_atom: module,
            uniq: MD5,
            lambdas: vec![FunLambda {
                index: 0,
                old_uniq: 12_345,
                arity: 0,
            }]
            .into(),
        },
    );
    atoms.attach_fun_table(funs);
    let mut region = RegionOwner::with_capacity(8192, 0);
    region
        .with_heap_mut(|hm| {
            let local = hm.alloc_closure(CLOSURE_FLAG_HAS_MOD_ID, 1, &[]);
            let refs: Vec<RawWord> = [&[17][..], &[17, 0, 0, 0, 0]]
                .into_iter()
                .map(|ids| {
                    let encoded = external_ref_words(NodeSlot(3), ids).unwrap();
                    let words = encoded.as_words();
                    let top = hm.young_top;
                    hm.young[top..top + words.len()].copy_from_slice(words);
                    hm.young_top += words.len();
                    RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
                })
                .collect();
            let creator = RawWord::local_pid(0, 0, 1);
            let mut sink = HeapMutSink::new(hm, &atoms);
            let wire_copy = sink
                .write_wire_fun(module, 0, 0, 0, 12_345, &MD5, creator, &[])
                .unwrap();
            let ints = |n| (0..n).map(|i| (RawWord::small(i), RawWord::small(i)));

            let mut pairs: Vec<_> = ints(32).collect();
            pairs.push((local, RawWord::small(-1)));
            let map = sink.write_map_pairs(&pairs).unwrap();
            pairs.push((wire_copy, RawWord::small(-2)));
            assert_eq!(
                sink.write_map_pairs(&pairs),
                Err(CoreEncodeError::MapDuplicateKey)
            );

            let mut pairs: Vec<_> = ints(40).collect();
            pairs.extend(refs.iter().map(|&r| (r, RawWord::small(0))));
            assert_eq!(
                sink.write_map_pairs(&pairs),
                Err(CoreEncodeError::MapDuplicateKey)
            );

            let mut pairs: Vec<_> = ints(30).collect();
            for u in 1..=3_u8 {
                let fun = sink
                    .write_wire_fun(module, 0, 0, 0, 12_345, &[u; 16], creator, &[])
                    .unwrap();
                pairs.push((fun, RawWord::small(i64::from(u))));
            }
            let distinct = sink.write_map_pairs(&pairs).unwrap();

            for key in [local, wire_copy] {
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(hm, Some(&atoms), map, key),
                    Ok(RawWord::small(-1))
                );
            }
            assert_eq!(
                dreamvm_core_heap::term_cmp::map_size(&*hm, distinct),
                Some(33)
            );
        })
        .unwrap();
}

#[test]
fn cross_vm_owned_term_rewrites_cold_handles_and_externalizes_foreign_identities() {
    use dreamvm_core_heap::cold_resources::{SharedColdResourceTable, read_cold_handle};
    use dreamvm_core_word::{
        AtomTable, BrandWord, HDR_EXTERNAL_ID, HDR_LOCAL_REF, HDR_SUBTAG_MASK, NodeIdentityTable,
    };
    use dreamvm_resources::core_resource::CoreResource;
    use erly_symbols::{Atom, Pid as ErlyPid, Port as ErlyPort, Ref as ErlyRef};

    struct Payload(#[allow(dead_code)] u32);

    let atoms_a = Arc::new(AtomTable::with_bootstrap());
    let atoms_b = Arc::new(AtomTable::with_bootstrap());
    let nodes_a = Arc::new(NodeIdentityTable::new());
    let nodes_b = Arc::new(NodeIdentityTable::new());
    nodes_a.set_local("node_a@host", 1);
    nodes_b.set_local("node_b@host", 2);
    let res_a = Arc::new(SharedColdResourceTable::new());
    let res_b = Arc::new(SharedColdResourceTable::new());

    let handle_a = CoreResource::new_unregistered(Payload(11));
    let handle_b = CoreResource::new_unregistered(Payload(22));
    // Pre-allocate slot 0 in `res_b` so any unrewritten slot-0 handle would alias `handle_b`.
    let _b_keep = handle_b.shared_cold_ref(&res_b);

    let pid_a = ErlyPid::new(Atom::known("node_a@host"), 7, 0, 1);
    let port_a = ErlyPort::new(Atom::known("node_a@host"), 9, 1);
    let ref_a = ErlyRef::new(Atom::known("node_a@host"), 1, &[1, 2, 3]).unwrap();

    // Encode `(handle_a, pid_a, port_a, ref_a)` in VM A and capture as `OwnedTerm`.
    let mut owner_a = RegionOwner::with_capacity(256, 32);
    let (root_a, ov_a) = owner_a
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms_a)
                .with_shared_cold_table(&res_a)
                .with_node_table(&nodes_a)
                .with_local_node("node_a@host", 1);
            (
                handle_a.clone(),
                pid_a.clone(),
                port_a.clone(),
                ref_a.clone(),
            )
                .encode_beam(&mut sink)
                .unwrap()
        })
        .unwrap();
    assert!(ov_a.is_none());
    let node_a_atom = Atom::known("node_a@host");
    let node_b_atom = Atom::known("node_b@host");
    let owned_a = owner_a
        .with_turn_read(root_a, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms_a, &scratch)
                .with_shared_cold_table(&res_a)
                .with_node_table(&nodes_a)
                .with_local_node(&node_a_atom, 1)
                .with_vm_arcs(&atoms_a, Some(&res_a), Some(&nodes_a));
            OwnedTerm::decode_beam(&dec, bw).unwrap()
        })
        .unwrap();

    // 1. Encode into VM B with a DIFFERENT local node identity -> HDR_COLD_HANDLE becomes
    //    HDR_EXTERNAL_ID (EXT_KIND_REF), no ColdRef inserted into owner_b.cold, and
    //    pid_a/port_a/ref_a are externalized preserving node_a@host!
    let mut owner_b = RegionOwner::with_capacity(256, 32);
    let (root_b, ov_b) = owner_b
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms_b)
                .with_shared_cold_table(&res_b)
                .with_node_table(&nodes_b)
                .with_local_node("node_b@host", 2);
            owned_a.encode_beam(&mut sink).unwrap()
        })
        .unwrap();
    assert!(ov_b.is_none());
    assert!(
        owner_b.cold.is_empty(),
        "destination heap must not receive source VM ColdRef custody"
    );
    owner_b
        .with_turn_read(root_b, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms_b, &scratch)
                .with_shared_cold_table(&res_b)
                .with_node_table(&nodes_b)
                .with_local_node(&node_b_atom, 2);
            let (_, dec_pid, dec_port, dec_ref): (ErlyRef, ErlyPid, ErlyPort, ErlyRef) =
                BeamDecode::decode_beam(&dec, bw).unwrap();
            let tup_idx = bw.raw().ptr_index();
            let r_raw = read.space_slice(bw.raw().0)[tup_idx + 1];
            let r_word = BrandWord::from_raw_unchecked_brand(r_raw);
            assert!(
                read_cold_handle(read, r_word).is_none(),
                "foreign HDR_COLD_HANDLE must be rewritten to a plain reference"
            );
            let hdr = read.space_slice(r_raw.0)[r_raw.ptr_index()].0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_EXTERNAL_ID);
            assert_eq!(dec_pid, pid_a);
            assert_eq!(dec_port, port_a);
            assert_eq!(dec_ref, ref_a);
        })
        .unwrap();

    // 2. Encode into VM B with the SAME local node identity (e.g. both unnamed) ->
    //    HDR_COLD_HANDLE becomes HDR_LOCAL_REF with zero destination ColdRef custody.
    let mut owner_same = RegionOwner::with_capacity(256, 32);
    let (root_same, ov_same) = owner_same
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms_b)
                .with_shared_cold_table(&res_b)
                .with_node_table(&nodes_b)
                .with_local_node("node_a@host", 1);
            owned_a.encode_beam(&mut sink).unwrap()
        })
        .unwrap();
    assert!(ov_same.is_none());
    assert!(owner_same.cold.is_empty());
    owner_same
        .with_turn_read(root_same, |read, bw| {
            let tup_idx = bw.raw().ptr_index();
            let r_raw = read.space_slice(bw.raw().0)[tup_idx + 1];
            let r_word = BrandWord::from_raw_unchecked_brand(r_raw);
            assert!(read_cold_handle(read, r_word).is_none());
            let hdr = read.space_slice(r_raw.0)[r_raw.ptr_index()].0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_LOCAL_REF);
        })
        .unwrap();

    // 3. Capture `owned_b` in VM B WITHOUT `with_vm_arcs`, then encode back into VM A:
    //    externalized `node_a@host` PID, Port, Ref, and live cold handle internalize back
    //    into VM A's native local representations!
    let owned_b = owner_b
        .with_turn_read(root_b, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms_b, &scratch)
                .with_shared_cold_table(&res_b)
                .with_node_table(&nodes_b)
                .with_local_node(&node_b_atom, 2);
            OwnedTerm::decode_beam(&dec, bw).unwrap()
        })
        .unwrap();
    let mut owner_back = RegionOwner::with_capacity(256, 32);
    let (root_back, ov_back) = owner_back
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms_a)
                .with_shared_cold_table(&res_a)
                .with_node_table(&nodes_a)
                .with_local_node("node_a@host", 1);
            owned_b.encode_beam(&mut sink).unwrap()
        })
        .unwrap();
    assert!(ov_back.is_none());
    assert!(
        !owner_back.cold.is_empty(),
        "live cold handle returning to its home VM must reunite with custody"
    );
    owner_back
        .with_turn_read(root_back, |read, bw| {
            let tup_idx = bw.raw().ptr_index();
            let slice = read.space_slice(bw.raw().0);
            let r_raw = slice[tup_idx + 1];
            let pid_raw = slice[tup_idx + 2];
            let port_raw = slice[tup_idx + 3];
            let ref_raw = slice[tup_idx + 4];
            assert!(
                read_cold_handle(read, BrandWord::from_raw_unchecked_brand(r_raw)).is_some(),
                "home-VM resource reference must reunite with HDR_COLD_HANDLE"
            );
            assert!(
                pid_raw.as_pid().is_some(),
                "home-VM PID must internalize to immediate"
            );
            assert!(
                port_raw.as_port().is_some(),
                "home-VM Port must internalize to immediate"
            );
            let ref_hdr = read.space_slice(ref_raw.0)[ref_raw.ptr_index()].0;
            assert_eq!(ref_hdr & HDR_SUBTAG_MASK, HDR_LOCAL_REF);
        })
        .unwrap();

    // 4. `TurnDecoder::with_shared_cold_table` without `with_vm_arcs` still retains the
    //    originating `SharedColdResourceTable` on `OwnedTerm` rather than falling back to
    //    a foreign `fallback_resources` table.
    let owned_no_arcs = owner_a
        .with_turn_read(root_a, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms_a, &scratch)
                .with_shared_cold_table(&res_a)
                .with_node_table(&nodes_a)
                .with_local_node(&node_a_atom, 1);
            OwnedTerm::decode_beam(&dec, bw).unwrap()
        })
        .unwrap();
    let (dec_res, _, _, _): (CoreResource<Payload>, ErlyPid, ErlyPort, ErlyRef) = owned_no_arcs
        .decode_with_tables(&atoms_b, Some(&res_b), Some(&nodes_b), &node_b_atom, 2)
        .unwrap();
    assert_eq!(dec_res.with_value(|p| p.0).unwrap(), 11);
}

#[test]
fn turn_byte_scratch_o1_pages_and_cohort_scalar_return() {
    let scratch = TurnByteScratch::new();
    let mut small_refs = Vec::new();
    for i in 0..1_200usize {
        let bytes = [(i & 0xFF) as u8, ((i >> 8) & 0xFF) as u8, 0xA5];
        small_refs.push((bytes, scratch.pin_inline(&bytes)));
    }
    for (expected, got) in &small_refs {
        assert_eq!(*got, expected.as_slice());
    }

    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(64, 16);
    let mut out = [RawWord::NIL; dreamvm_nif::core_codec::INLINE_EVAL_ARITY];
    let len = dreamvm_nif::with_encoded_eval_args(
        &(10i64, 20i64, 30i64),
        &mut owner,
        &atoms,
        None,
        None,
        "nonode@nohost",
        0,
        |_, roots| {
            out[..roots.len()].copy_from_slice(roots);
            Ok(roots.len())
        },
    )
    .unwrap();
    assert_eq!(len, 3);
    assert_eq!(out[0].as_small(), Some(10));
    assert_eq!(out[1].as_small(), Some(20));
    assert_eq!(out[2].as_small(), Some(30));
}
