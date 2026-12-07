#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use dreamvm_test_toolchain::output_bounded;
use std::process::{Command, Stdio};
use std::sync::RwLock;
use std::time::Duration;

static ORIGIN_TEST_GATE: RwLock<()> = RwLock::new(());

use dreamvm_core_heap::binary::alloc_binary_raw;
use dreamvm_core_heap::compare::{beam_cmp_in_source, beam_eq_exact_in_source};
use dreamvm_core_heap::etf_wire::{
    ATOM_CACHE_HASH_MOD, DIST_FRAG_CONT_TAG, DIST_FRAG_HEADER_TAG, DIST_FRAGMENT_SIZE,
    DIST_HEADER_TAG, DetachedEtfSlab, ETF_VERSION_MAGIC, EXT_KIND_PID, EXT_KIND_PORT, EXT_KIND_REF,
    EtfContext, EtfDecodeErr, EtfDecodeOpts, EtfEncodeOpts, FragmentFramer, FragmentReassembler,
    InAtomCache, MAX_ATOM_CHARACTERS, MAX_BIGINT_BYTES, TAG_ATOM_CACHE_REF, TAG_ATOM_EXT,
    TAG_ATOM_UTF8_EXT, TAG_EXPORT_EXT, TAG_LARGE_BIG_EXT, TAG_LARGE_TUPLE_EXT, TAG_LIST_EXT,
    TAG_MAP_EXT, TAG_NEW_PID_EXT, TAG_NEWER_REFERENCE_EXT, TAG_SMALL_ATOM_UTF8_EXT,
    TAG_SMALL_INTEGER_EXT, TAG_SMALL_TUPLE_EXT, TAG_STRING_EXT, TAG_V4_PORT_EXT, VmIdentity,
    decode_dist_atom_cache_section, decode_dist_body_to_heap, decode_etf_fast_probe,
    decode_etf_v131_to_detached, decode_etf_v131_to_detached_into, decode_etf_v131_to_heap,
    encode_etf_fast_probe, encode_etf_v131,
};
use dreamvm_core_heap::{AllocCategory, Binary, Processes, RegionOwner};
use dreamvm_core_word::{
    ATOM_OK, AtomTable, CLOSURE_FLAG_EXT_FUN, HeaderSubtag, HeaderWord, NodeIdentityTable, RawWord,
    SMALL_MAX, SMALL_MIN, SPACE_DETACHED, SPACE_YOUNG, TAG_BOXED,
};

fn erl_executable() -> Result<std::path::PathBuf, dreamvm_test_toolchain::OtpToolchainError> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()?;
    otp.require_canonical_beam()?;
    otp.executable("erl")
}

#[test]
fn otp29_nested_map_key_order_uses_the_first_decisive_field() {
    let expected = eval_erl_hex(
        "term_to_binary(#{#{{0,9}=>1,{a,0}=>0}=>1, #{{0,9}=>0,{a,0}=>1}=>2}, [deterministic])",
    );
    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
    let mut owner = RegionOwner::with_capacity(256, 16);
    owner
        .with_heap_mut(|heap| {
            let term = decode_etf_v131_to_heap(
                &expected,
                heap,
                &atoms,
                &nodes,
                &local_id,
                None,
                EtfDecodeOpts::default(),
            )
            .unwrap();
            assert_eq!(
                encode_etf_v131(
                    heap,
                    term.root,
                    &atoms,
                    &nodes,
                    &local_id,
                    EtfEncodeOpts {
                        deterministic: true,
                        ..EtfEncodeOpts::default()
                    },
                )
                .unwrap(),
                expected
            );
        })
        .unwrap();
}

#[test]
fn otp29_record_keys_sort_structurally_and_reject_duplicates() {
    let expected = eval_erl_hex(
        "begin R1 = binary_to_term(<<131,67,0,0,0,1,0,119,1,109,119,1,114,119,1,120,97,1>>), \
         R2 = binary_to_term(<<131,67,0,0,0,1,0,119,1,109,119,1,114,119,1,120,97,2>>), \
         term_to_binary(#{R1=>1,R2=>2}, [deterministic]) end",
    );
    let ([first, second], []) = expected[6..].as_chunks::<19>() else {
        panic!("expected two one-field records");
    };
    let mut reversed = expected[..6].to_vec();
    reversed.extend(second);
    reversed.extend(first);
    let mut duplicate = expected[..6].to_vec();
    duplicate.extend(first);
    duplicate.extend(first);
    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
    let opts = EtfDecodeOpts::default();
    let (slab, _) =
        decode_etf_v131_to_detached(&reversed, &atoms, &nodes, &local_id, None, opts).unwrap();
    assert_eq!(
        encode_etf_v131(
            &slab.as_turn_read(),
            slab.root,
            &atoms,
            &nodes,
            &local_id,
            EtfEncodeOpts {
                deterministic: true,
                ..EtfEncodeOpts::default()
            },
        )
        .unwrap(),
        expected
    );
    assert_eq!(
        decode_etf_v131_to_detached(&duplicate, &atoms, &nodes, &local_id, None, opts).err(),
        Some(EtfDecodeErr::BadArg)
    );
}

#[test]
fn detached_mixed_map_keeps_semantic_key_order_after_copy() {
    // Wire arrival puts {2} before {1}, so allocation order and term order differ.
    let bytes = [
        ETF_VERSION_MAGIC,
        TAG_MAP_EXT,
        0,
        0,
        0,
        2,
        TAG_SMALL_TUPLE_EXT,
        1,
        TAG_SMALL_INTEGER_EXT,
        2,
        TAG_SMALL_INTEGER_EXT,
        20,
        TAG_SMALL_TUPLE_EXT,
        1,
        TAG_SMALL_INTEGER_EXT,
        1,
        TAG_SMALL_INTEGER_EXT,
        10,
    ];
    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
    let opts = EtfDecodeOpts::default();
    let (slab, _) =
        decode_etf_v131_to_detached(&bytes, &atoms, &nodes, &local_id, None, opts).unwrap();
    let mut owner = RegionOwner::with_capacity(256, 16);
    owner
        .with_heap_mut(|heap| {
            let direct =
                decode_etf_v131_to_heap(&bytes, heap, &atoms, &nodes, &local_id, None, opts)
                    .unwrap()
                    .root;
            let transferred = slab.copy_root_to_heap(heap);
            assert!(dreamvm_core_heap::compare::beam_eq_exact_in_heap(
                heap,
                None,
                direct,
                transferred
            ));
        })
        .unwrap();
}

fn eval_erl_hex(expr: &str) -> Vec<u8> {
    let erl = erl_executable().expect("canonical pinned erl required");
    let script = format!(
        "Bin = ({expr}), io:format(\"~s~n\", [[io_lib:format(\"~2.16.0B\", [B]) || <<B:8>> <= Bin]])."
    );
    let mut cmd = Command::new(erl);
    cmd.args([
        "+S",
        "2:2",
        "-noshell",
        "-eval",
        &script,
        "-s",
        "init",
        "stop",
        "-env",
        "ERL_CRASH_DUMP",
        "/dev/null",
    ])
    .stdin(Stdio::null())
    .current_dir(std::env::temp_dir());
    let out = output_bounded(&mut cmd, Duration::from_secs(5));
    assert!(
        out.status.success(),
        "erl failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hex = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    assert!(hex.len().is_multiple_of(2), "odd hex output: {hex}");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn erl_roundtrip_etf(bytes: &[u8], deterministic: bool) -> Vec<u8> {
    let erl = erl_executable().expect("canonical pinned erl required");
    let hex_in: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    let opts = if deterministic {
        "[deterministic]"
    } else {
        "[]"
    };
    let script = format!(
        "In = list_to_binary([list_to_integer([A, B], 16) || <<A:8, B:8>> <= <<\"{hex_in}\">>]), \
         Term = binary_to_term(In), \
         Out = term_to_binary(Term, {opts}), \
         io:format(\"~s~n\", [[io_lib:format(\"~2.16.0B\", [B]) || <<B:8>> <= Out]])."
    );
    let mut cmd = Command::new(erl);
    cmd.args([
        "-noshell",
        "-eval",
        &script,
        "-s",
        "init",
        "stop",
        "-env",
        "ERL_CRASH_DUMP",
        "/dev/null",
    ])
    .stdin(Stdio::null())
    .current_dir(std::env::temp_dir());
    let out = output_bounded(&mut cmd, Duration::from_secs(5));
    assert!(
        out.status.success(),
        "erl rejected ETF bytes ({hex_in}): {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hex_out = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (0..hex_out.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex_out[i..i + 2], 16).unwrap())
        .collect()
}

fn erl_eval_script(expr: &str) -> String {
    let erl = erl_executable().expect("canonical pinned erl required");
    let mut cmd = Command::new(erl);
    cmd.args([
        "-noshell",
        "-eval",
        expr,
        "-s",
        "init",
        "stop",
        "-env",
        "ERL_CRASH_DUMP",
        "/dev/null",
    ])
    .stdin(Stdio::null())
    .current_dir(std::env::temp_dir());
    let out = output_bounded(&mut cmd, Duration::from_secs(5));
    assert!(
        out.status.success(),
        "erl failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn otp29_bidirectional_differential_primitives_bigints_floats_atoms_binaries_and_ids() {
    let _guard = ORIGIN_TEST_GATE.read().unwrap();

    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
    let mut owner = RegionOwner::with_capacity(2048, 2048);

    let utf8_atom = atoms.intern("héllo_🦀_αβγ");
    let empty_atom = atoms.intern("");
    let long_atom_str = "å".repeat(200); // 400 UTF-8 bytes (> 255 -> ATOM_UTF8_EXT 118!)
    let long_atom = atoms.intern(&long_atom_str);
    let lists_atom = atoms.intern("lists");
    let reverse_atom = atoms.intern("reverse");

    let (root, ov) = owner
        .with_heap_mut(|heap| {
            // Integers across Small/i32/small-integer/BigInt boundaries
            let nums = [
                RawWord::small(0),
                RawWord::small(1),
                RawWord::small(255),
                RawWord::small(256),
                RawWord::small(-1),
                RawWord::small(i64::from(i32::MIN)),
                RawWord::small(i64::from(i32::MAX)),
                RawWord::small(SMALL_MIN),
                RawWord::small(SMALL_MAX),
                dreamvm_core_heap::bigint::from_sign_and_limbs(
                    heap,
                    false,
                    &[SMALL_MIN.unsigned_abs()],
                ), // SMALL_MAX + 1
                dreamvm_core_heap::bigint::from_sign_and_limbs(
                    heap,
                    true,
                    &[SMALL_MIN.unsigned_abs() + 1],
                ), // SMALL_MIN - 1
                dreamvm_core_heap::bigint::from_sign_and_limbs(heap, false, &[0, 0, 0, 1 << 8]), // 2^200
                dreamvm_core_heap::bigint::from_sign_and_limbs(heap, true, &[12345, 0, 0, 1 << 8]), // -(2^200 + 12345)
            ];
            let mut big_limbs_300 = vec![0u64; 36]; // 288 bytes -> LARGE_BIG_EXT (111)!
            big_limbs_300[0] = 0xDEAD_BEEF_CAFE_BABEu64;
            big_limbs_300[35] = 0x1234_5678u64;
            let large_big =
                dreamvm_core_heap::bigint::from_sign_and_limbs(heap, false, &big_limbs_300);

            // Floats including -0.0 vs +0.0
            let pos_zero = heap.alloc_float(0.0);
            let neg_zero = heap.alloc_float(-0.0);
            let pi = heap.alloc_float(core::f64::consts::PI);

            // Binaries & bitstrings (1..=7 tail bits)
            let empty_bin = alloc_binary_raw(heap, &[]);
            let heap_bin = alloc_binary_raw(heap, b"dreamvm-heap-bin");
            let refc_bin = alloc_binary_raw(heap, &[0xAB; 120]);

            // SubBin byte slice
            let sub_byte =
                dreamvm_core_heap::binary::sub_binary_slice_raw(heap, refc_bin, 10, 16).unwrap();

            // Bitstrings with 1..=7 tail bits
            let mut bitstrings = Vec::new();
            for bits in 1..=7usize {
                let b = alloc_binary_raw(heap, &[0xFF, 0xFF]);
                let sub = dreamvm_core_heap::binary::sub_bitstring_slice_raw(heap, b, 0, 8 + bits)
                    .unwrap();
                bitstrings.push(sub);
            }
            let large_bs_backing = alloc_binary_raw(heap, &[0x5A; 100]);
            let large_bs = dreamvm_core_heap::binary::sub_bitstring_slice_raw(
                heap,
                large_bs_backing,
                0,
                99 * 8 + 5,
            )
            .unwrap();

            // Lists: [], STRING_EXT, >65535 list, improper list
            let mut str_list = RawWord::nil();
            for &ch in b"hello".iter().rev() {
                str_list = heap.alloc_cons(RawWord::small(i64::from(ch)), str_list);
            }
            let tail_imp = heap.alloc_cons(RawWord::small(2), RawWord::small(3));
            let improper = heap.alloc_cons(RawWord::small(1), tail_imp);

            // External fun: fun lists:reverse/1
            let ext_fun = heap.alloc_closure(
                CLOSURE_FLAG_EXT_FUN,
                (u64::from(lists_atom) << 32) | u64::from(reverse_atom),
                &[RawWord::small(1)],
            );

            // Local pid, port, local ref, and remote ExtPid/ExtPort/ExtRef
            let local_pid = RawWord::local_pid(3, 17, 4242);
            let local_port = RawWord::port(99, 5);
            let local_ref = {
                let hdr = RawWord(HeaderWord::new(HeaderSubtag::LocalRef, 0, 777).0);
                let top = heap.young_top;
                heap.young[top] = hdr;
                heap.young[top + 1] = RawWord((u64::from(555u32) << 32) | u64::from(333u32));
                heap.young_top = top + 2;
                RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
            };

            let remote_slot = nodes.intern("remote@127.0.0.1", 42);
            let alloc_ext =
                |h: &mut dreamvm_core_heap::HeapMut<'_>, kind: u8, payload: u64, w1: u64| {
                    let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, kind, payload).0);
                    let top = h.young_top;
                    h.young[top] = hdr;
                    h.young[top + 1] = RawWord(w1);
                    h.young_top = top + 2;
                    RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
                };
            let ext_pid = alloc_ext(
                heap,
                EXT_KIND_PID,
                u64::from(remote_slot.0),
                (u64::from(9u32) << 32) | u64::from(88u32),
            );
            let ext_port = alloc_ext(
                heap,
                EXT_KIND_PORT,
                u64::from(remote_slot.0),
                0x1234_5678_9ABC,
            );
            let ext_ref = alloc_ext(
                heap,
                EXT_KIND_REF,
                (u64::from(303u32) << 17) | u64::from(remote_slot.0),
                (u64::from(202u32) << 32) | u64::from(101u32),
            );

            // Tuple with 300 elements (LARGE_TUPLE_EXT 105)
            let large_elems: Vec<RawWord> = (0..300i64).map(RawWord::small).collect();
            let large_tuple = heap.alloc_tuple(&large_elems);

            let mut all = nums.to_vec();
            all.extend([
                large_big,
                pos_zero,
                neg_zero,
                pi,
                RawWord::atom(ATOM_OK),
                RawWord::atom(utf8_atom),
                RawWord::atom(empty_atom),
                RawWord::atom(long_atom),
                RawWord::EMPTY_TUPLE,
                RawWord::nil(),
                empty_bin,
                heap_bin,
                refc_bin,
                sub_byte,
                large_bs,
                str_list,
                improper,
                ext_fun,
                local_pid,
                local_port,
                local_ref,
                ext_pid,
                ext_port,
                ext_ref,
                large_tuple,
            ]);
            all.extend(bitstrings);
            let root = heap.alloc_tuple(&all);
            (root, [large_big, large_tuple, str_list])
        })
        .unwrap();
    let (root, tagged) = root;
    assert!(ov.is_none());

    // Encode from TurnRead -> verify OTP 29 accepts and re-encodes byte-identically!
    let encoded_turn = owner
        .with_turn_read(root, |read, _| {
            encode_etf_v131(
                read,
                root,
                &atoms,
                &nodes,
                &local_id,
                EtfEncodeOpts::default(),
            )
            .unwrap()
        })
        .unwrap();

    // The 288-byte bigint, the 300-tuple and the byte list each take the
    // expected external tag (the byte after the version magic).
    for (term, tag) in
        tagged
            .into_iter()
            .zip([TAG_LARGE_BIG_EXT, TAG_LARGE_TUPLE_EXT, TAG_STRING_EXT])
    {
        let encoded = owner
            .with_turn_read(term, |read, _| {
                encode_etf_v131(
                    read,
                    term,
                    &atoms,
                    &nodes,
                    &local_id,
                    EtfEncodeOpts::default(),
                )
                .unwrap()
            })
            .unwrap();
        assert_eq!(encoded[1], tag);
    }

    let otp_reencoded = erl_roundtrip_etf(&encoded_turn, false);
    assert_eq!(
        encoded_turn, otp_reencoded,
        "DREAM encode_etf_v131 must be byte-for-byte identical to OTP 29 term_to_binary"
    );

    // Also encode directly from &HeapMut<'_> and compare byte-for-byte!
    let (encoded_heap, _) = owner
        .with_heap_mut(|heap| {
            encode_etf_v131(
                heap,
                root,
                &atoms,
                &nodes,
                &local_id,
                EtfEncodeOpts::default(),
            )
            .unwrap()
        })
        .unwrap();
    assert_eq!(encoded_turn, encoded_heap);

    // Decode OTP's bytes into a DetachedEtfSlab and into a HeapMut: each consumes
    // the whole input and re-encodes to the same bytes.
    let (slab, used_det) = decode_etf_v131_to_detached(
        &otp_reencoded,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(used_det, otp_reencoded.len());
    let reencoded_from_slab = encode_etf_v131(
        &slab.as_turn_read(),
        slab.root,
        &atoms,
        &nodes,
        &local_id,
        EtfEncodeOpts::default(),
    )
    .unwrap();
    assert_eq!(otp_reencoded, reencoded_from_slab);
    drop(slab);

    let mut dst_owner = RegionOwner::with_capacity(4096, 4096);
    let (dec_heap, _) = dst_owner
        .with_heap_mut(|heap| {
            decode_etf_v131_to_heap(
                &otp_reencoded,
                heap,
                &atoms,
                &nodes,
                &local_id,
                None,
                EtfDecodeOpts::default(),
            )
            .unwrap()
        })
        .unwrap();
    assert_eq!(dec_heap.bytes_consumed, otp_reencoded.len());
    dst_owner
        .with_heap_mut(|heap| {
            let reencoded = encode_etf_v131(
                heap,
                dec_heap.root,
                &atoms,
                &nodes,
                &local_id,
                EtfEncodeOpts::default(),
            )
            .unwrap();
            assert_eq!(otp_reencoded, reencoded);
        })
        .unwrap();

    // Verify OTP -> DREAM canonicalization of -(1<<60) (SMALL_MIN) vs +(1<<60) (SMALL_MAX + 1)
    // and -0.0 vs +0.0!
    let otp_neg_2_60 = eval_erl_hex("term_to_binary(-(1 bsl 60))");
    let otp_pos_2_60 = eval_erl_hex("term_to_binary(1 bsl 60)");
    let (s_neg, _) = decode_etf_v131_to_detached(
        &otp_neg_2_60,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(s_neg.root, RawWord::small(SMALL_MIN));

    let (s_pos, _) = decode_etf_v131_to_detached(
        &otp_pos_2_60,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert!(s_pos.root.as_small().is_none());
    let big_at = s_pos.root.ptr_index();
    assert_eq!(
        s_pos.words[big_at].0 & dreamvm_core_word::HDR_SUBTAG_MASK,
        dreamvm_core_word::HDR_BIG_INT
    );
    // One positive limb holding exactly 2^60.
    assert_eq!(
        s_pos.words[big_at],
        RawWord::big_int_header(false, 1),
        "2^60 decodes as a one-limb positive bigint"
    );
    assert_eq!(s_pos.words[big_at + 1], RawWord(1 << 60));

    // Verify STRING_EXT 65535 vs 65536 boundary matches OTP 29!
    let otp_str_65535 = eval_erl_hex("term_to_binary(lists:duplicate(65535, $a))");
    let otp_str_65536 = eval_erl_hex("term_to_binary(lists:duplicate(65536, $a))");
    assert_eq!(otp_str_65535[1], TAG_STRING_EXT);
    assert_eq!(otp_str_65536[1], TAG_LIST_EXT);

    let (d_65535, _) = decode_etf_v131_to_detached(
        &otp_str_65535,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    let (d_65536, _) = decode_etf_v131_to_detached(
        &otp_str_65536,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(
        encode_etf_v131(
            &d_65535.as_turn_read(),
            d_65535.root,
            &atoms,
            &nodes,
            &local_id,
            EtfEncodeOpts::default(),
        )
        .unwrap(),
        otp_str_65535
    );
    assert_eq!(
        encode_etf_v131(
            &d_65536.as_turn_read(),
            d_65536.root,
            &atoms,
            &nodes,
            &local_id,
            EtfEncodeOpts::default(),
        )
        .unwrap(),
        otp_str_65536
    );
}

#[test]
fn otp29_deterministic_maps_flatmap_hamt_and_duplicate_key_rejection() {
    let _guard = ORIGIN_TEST_GATE.read().unwrap();

    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);

    // 1. Small map (<= 32 keys) with mixed types including -0.0, +0.0, 1, 1.0, BigInt, tuples, bins, atoms!
    let otp_small_det = eval_erl_hex(
        "term_to_binary(#{ \
            z => 1, a => 2, 1 => 3, 1.0 => 4, -0.0 => 5, 0.0 => 6, \
            (1 bsl 100) => 7, -(1 bsl 100) => 8, \
            {b, 1} => 9, {a, 2} => 10, {} => 11, \
            [] => 12, [1] => 13, \
            <<>> => 14, <<\"x\">> => 15, <<5:3>> => 16, \
            #{k => 1} => 17, #{} => 18 \
        }, [deterministic])",
    );

    let (slab_small, _) = decode_etf_v131_to_detached(
        &otp_small_det,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(
        slab_small.words[slab_small.root.ptr_index()].0 & dreamvm_core_word::HDR_SUBTAG_MASK,
        dreamvm_core_word::HDR_FLATMAP
    );
    let dream_small_det = encode_etf_v131(
        &slab_small.as_turn_read(),
        slab_small.root,
        &atoms,
        &nodes,
        &local_id,
        EtfEncodeOpts {
            deterministic: true,
            local: false,
        },
    )
    .unwrap();
    assert_eq!(
        dream_small_det, otp_small_det,
        "FlatMap [deterministic] output must match OTP 29 byte-for-byte"
    );

    // 2. Large HAMT map (> 32 keys: 120 keys mixing atoms, ints, binaries, tuples!)
    let otp_large_det = eval_erl_hex(
        "begin M = maps:from_list([{I, I*10} || I <- lists:seq(1, 60)] ++ \
            [{list_to_atom(\"k_\" ++ integer_to_list(I)), I} || I <- lists:seq(1, 40)] ++ \
            [{{pair, I}, integer_to_binary(I)} || I <- lists:seq(1, 20)]), \
         term_to_binary(M, [deterministic]) end",
    );

    let (slab_large, _) = decode_etf_v131_to_detached(
        &otp_large_det,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(
        slab_large.words[slab_large.root.ptr_index()].0 & dreamvm_core_word::HDR_SUBTAG_MASK,
        dreamvm_core_word::HDR_HAMT_NODE
    );
    let dream_large_det = encode_etf_v131(
        &slab_large.as_turn_read(),
        slab_large.root,
        &atoms,
        &nodes,
        &local_id,
        EtfEncodeOpts {
            deterministic: true,
            local: false,
        },
    )
    .unwrap();
    assert_eq!(
        dream_large_det, otp_large_det,
        "HAMT (120 keys) [deterministic] output must match OTP 29 byte-for-byte"
    );

    // Also verify HAMT decode into HeapMut and lookup via `map_get_general`!
    let mut owner = RegionOwner::with_capacity(4096, 4096);
    let (decoded_map, _) = owner
        .with_heap_mut(|heap| {
            decode_etf_v131_to_heap(
                &otp_large_det,
                heap,
                &atoms,
                &nodes,
                &local_id,
                None,
                EtfDecodeOpts::default(),
            )
            .unwrap()
        })
        .unwrap();
    let k_atom = atoms.intern("k_17");
    owner
        .with_turn_read(decoded_map.root, |read, _| {
            let v1 = dreamvm_core_heap::term_cmp::map_get_general(
                read,
                None,
                decoded_map.root,
                RawWord::small(42),
                None,
            )
            .unwrap();
            assert_eq!(v1, Some(RawWord::small(420)));
            let v2 = dreamvm_core_heap::term_cmp::map_get_general(
                read,
                None,
                decoded_map.root,
                RawWord::atom(k_atom),
                None,
            )
            .unwrap();
            assert_eq!(v2, Some(RawWord::small(17)));
        })
        .unwrap();

    // 3. Duplicate wire keys in MAP_EXT are rejected as BadArg. This leg checks
    // DREAM's detached decoder alone; OTP's own refusal of duplicate keys is in
    // its map decoding (`erts/emulator/beam/external.c`), not run here.
    let dup_map = [131u8, 116, 0, 0, 0, 2, 97, 1, 97, 10, 97, 1, 97, 20];
    assert_eq!(
        decode_etf_v131_to_detached(
            &dup_map,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );
    // Boxed duplicate keys (`<<"x">>`) must also be rejected!
    let dup_bin_map = [
        131u8, 116, 0, 0, 0, 2, 109, 0, 0, 0, 1, b'x', 97, 1, 109, 0, 0, 0, 1, b'x', 97, 2,
    ];
    assert_eq!(
        decode_etf_v131_to_detached(
            &dup_bin_map,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );
}

#[test]
fn heap_mut_tag_overflow_spill_and_5000_deep_structures_round_trip() {
    let _guard = ORIGIN_TEST_GATE.read().unwrap();
    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
    let key_atom = atoms.intern("deep_k");

    // 1. A tiny Young heap makes construction spill into overflow; decoding the
    // encoded term back into that full heap must give an equal term.
    let mut tiny_owner = RegionOwner::with_capacity(2, 16);
    let (ov_encode, ov) = tiny_owner
        .with_heap_mut(|heap| {
            // Allocate enough objects to force OverflowScratch!
            let b1 = alloc_binary_raw(heap, b"overflow-payload-1");
            let b2 = dreamvm_core_heap::bigint::from_sign_and_limbs(heap, false, &[0, 1]);
            let t = heap.alloc_tuple(&[RawWord::atom(ATOM_OK), b1, b2]);
            let list = heap.alloc_cons(t, RawWord::nil());
            assert!(heap.has_overflow(), "must spill into OverflowScratch");
            let wire = encode_etf_v131(
                heap,
                list,
                &atoms,
                &nodes,
                &local_id,
                EtfEncodeOpts::default(),
            )
            .unwrap();

            // Decode straight back into the already-full HeapMut.
            let dec = decode_etf_v131_to_heap(
                &wire,
                heap,
                &atoms,
                &nodes,
                &local_id,
                None,
                EtfDecodeOpts::default(),
            )
            .unwrap();
            assert!(beam_eq_exact_in_source(heap, None, list, dec.root));
            wire
        })
        .unwrap();
    assert!(ov.is_some());
    assert!(!ov_encode.is_empty());

    // 2. 5,000-deep nested list, tuple and singleton map, each round-tripped once on
    // the default test stack.
    let mut big_owner = RegionOwner::with_capacity(131_072, 131_072);
    let (deep_terms, ov2) = big_owner
        .with_heap_mut(|heap| {
            let mut deep_list = RawWord::small(42);
            for i in 0..5_000i64 {
                deep_list = heap.alloc_cons(RawWord::small(i), deep_list);
            }
            let mut deep_tuple = RawWord::atom(ATOM_OK);
            for i in 0..5_000i64 {
                deep_tuple = heap.alloc_tuple2(RawWord::small(i), deep_tuple);
            }
            let mut deep_map = RawWord::small(99);
            for _ in 0..5_000 {
                let kt = dreamvm_core_heap::flatmap::alloc_key_tuple_raw(
                    heap,
                    &[RawWord::atom(key_atom)],
                )
                .1;
                deep_map = dreamvm_core_heap::flatmap::alloc_flatmap_with_descriptor_raw(
                    heap,
                    dreamvm_core_word::FLATMAP_FLAG_ALL_ATOMS
                        | dreamvm_core_word::FLATMAP_FLAG_SORTED_CANON,
                    kt,
                    &[deep_map],
                )
                .unwrap();
            }
            // A two-key map whose keys are distinct 5,000-deep nested tuples, so
            // encoding compares deep keys.
            let mut deep_key_a = RawWord::small(1);
            let mut deep_key_b = RawWord::small(2);
            for _ in 0..5_000 {
                deep_key_a = heap.alloc_tuple2(RawWord::atom(ATOM_OK), deep_key_a);
                deep_key_b = heap.alloc_tuple2(RawWord::atom(ATOM_OK), deep_key_b);
            }
            let cmp_map = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                heap,
                &[
                    (deep_key_b, RawWord::small(20)),
                    (deep_key_a, RawWord::small(10)),
                ],
            )
            .unwrap();
            (deep_list, deep_tuple, deep_map, cmp_map)
        })
        .unwrap();
    assert!(ov2.is_none());

    for term in [deep_terms.0, deep_terms.1, deep_terms.2, deep_terms.3] {
        let encoded = big_owner
            .with_turn_read(term, |read, _| {
                encode_etf_v131(
                    read,
                    term,
                    &atoms,
                    &nodes,
                    &local_id,
                    EtfEncodeOpts {
                        deterministic: true,
                        local: false,
                    },
                )
                .unwrap()
            })
            .unwrap();
        let (slab, consumed) = decode_etf_v131_to_detached(
            &encoded,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default(),
        )
        .unwrap();
        assert_eq!(consumed, encoded.len());
        let reencoded = encode_etf_v131(
            &slab.as_turn_read(),
            slab.root,
            &atoms,
            &nodes,
            &local_id,
            EtfEncodeOpts {
                deterministic: true,
                local: false,
            },
        )
        .unwrap();
        assert_eq!(reencoded, encoded);
    }
}

#[test]
fn safe_used_caps_and_adversarial_fuzz_bytes_never_panic_or_oom() {
    let _guard = ORIGIN_TEST_GATE.read().unwrap();
    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);

    // 1. `[safe]` rejects unknown atom without interning!
    let unknown_atom_etf = [
        ETF_VERSION_MAGIC,
        119,
        17,
        b'u',
        b'n',
        b'k',
        b'n',
        b'o',
        b'w',
        b'n',
        b'_',
        b's',
        b'a',
        b'f',
        b'e',
        b'_',
        b'a',
        b't',
        b'o',
        b'm',
    ];
    let safe_opts = EtfDecodeOpts {
        safe: true,
        ..EtfDecodeOpts::default()
    };
    assert_eq!(
        decode_etf_v131_to_detached(
            &unknown_atom_etf,
            &atoms,
            &nodes,
            &local_id,
            None,
            safe_opts
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );
    // Confirm atom was NOT interned into AtomTable!
    let still_absent = atoms.with_read_slice(|s| !s.iter().any(|a| a == "unknown_safe_atom"));
    assert!(still_absent, "[safe] must NOT intern rejected atoms");

    // 2. `[safe]` rejects unknown remote node even when node atom already exists!
    let _known_node_atom = atoms.intern("unknown_peer@10.0.0.2");
    let mut remote_pid_wire = vec![ETF_VERSION_MAGIC, 88, 119, 21];
    remote_pid_wire.extend_from_slice(b"unknown_peer@10.0.0.2");
    remote_pid_wire.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3]);
    assert_eq!(
        decode_etf_v131_to_detached(&remote_pid_wire, &atoms, &nodes, &local_id, None, safe_opts)
            .err(),
        Some(EtfDecodeErr::BadArg)
    );
    assert!(nodes.resolve(dreamvm_core_word::NodeSlot(0)).is_none());

    // 3. `[used]` returns exact bytes_consumed with trailing junk!
    let with_trailing = [ETF_VERSION_MAGIC, 97, 42, 0xFF, 0xEE, 0xDD];
    let (slab_used, used) = decode_etf_v131_to_detached(
        &with_trailing,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts {
            used: true,
            ..EtfDecodeOpts::default()
        },
    )
    .unwrap();
    assert_eq!(slab_used.root, RawWord::small(42));
    assert_eq!(used, 3);

    // 4. Oversized length fields are refused with typed errors.
    let huge_bin = [ETF_VERSION_MAGIC, 109, 0xFF, 0xFF, 0xFF, 0xFF];
    assert_eq!(
        decode_etf_v131_to_detached(
            &huge_bin,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::SystemLimit)
    );
    let huge_bin_under_cap = [ETF_VERSION_MAGIC, 109, 0x01, 0x00, 0x00, 0x00]; // 16 MiB
    assert_eq!(
        decode_etf_v131_to_detached(
            &huge_bin_under_cap,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::Truncated)
    );
    let huge_list = [ETF_VERSION_MAGIC, 108, 0xFF, 0xFF, 0xFF, 0xFF];
    assert_eq!(
        decode_etf_v131_to_detached(
            &huge_list,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::Truncated)
    );
    // Past `MAX_ARITYVAL`, so refused before its elements are looked for.
    let huge_tuple = [ETF_VERSION_MAGIC, 105, 0xFF, 0xFF, 0xFF, 0xFF];
    assert_eq!(
        decode_etf_v131_to_detached(
            &huge_tuple,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );
    let huge_map = [ETF_VERSION_MAGIC, 116, 0xFF, 0xFF, 0xFF, 0xFF];
    assert_eq!(
        decode_etf_v131_to_detached(
            &huge_map,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::Truncated)
    );
    let huge_big = [
        ETF_VERSION_MAGIC,
        TAG_LARGE_BIG_EXT,
        0x00,
        0x01,
        0x00,
        0x00,
        0,
    ];
    const { assert!(MAX_BIGINT_BYTES < 0x10000) };
    assert_eq!(
        decode_etf_v131_to_detached(
            &huge_big,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::SystemLimit)
    );
    // Reject NaN and infinite floats, ATOM_CACHE_REF outside dist, bad BIT_BINARY_EXT!
    assert_eq!(
        decode_etf_v131_to_detached(
            &[131, 70, 127, 248, 0, 0, 0, 0, 0, 0],
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );
    assert_eq!(
        decode_etf_v131_to_detached(
            &[131, 70, 127, 240, 0, 0, 0, 0, 0, 0],
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );
    assert_eq!(
        decode_etf_v131_to_detached(
            &[131, 82, 0],
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );
    assert_eq!(
        decode_etf_v131_to_detached(
            &[131, 77, 0, 0, 0, 1, 0, 42],
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );

    // 5. 2,000 seeded short random inputs: decoding returns without panicking.
    // Results are not checked; the typed refusals above carry the semantics.
    let mut rng: u64 = 0x517C_C1B7_2722_0A95;
    let mut next_u64 = || {
        rng = rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let mut fuzz_buf = Vec::new();
    for _ in 0..2000 {
        fuzz_buf.clear();
        fuzz_buf.push(ETF_VERSION_MAGIC);
        let len = (next_u64() as usize) % 64;
        for _ in 0..len {
            fuzz_buf.push((next_u64() >> 16) as u8);
        }
        let _ = decode_etf_v131_to_detached(
            &fuzz_buf,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default(),
        );
    }
}

#[test]
fn dist_header_out_atom_cache_interleaved_fragments_and_zero_origin_leak() {
    let _excl = ORIGIN_TEST_GATE.write().unwrap();
    assert_eq!(Processes::live_bytes(), 0);
    assert_eq!(Binary::live_bytes(), 0);

    {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "dream@127.0.0.1", 1);
        let ctx = EtfContext {
            atoms: &atoms,
            nodes: &nodes,
            local_id: &local_id,
            cold_table: None,
        };

        // Choose two atoms that collide modulo `ATOM_CACHE_HASH_MOD = 2039`!
        let collide_a = atoms.intern("collide_a");
        // Atoms take consecutive ids, so interning fresh candidates reaches the id
        // exactly `ATOM_CACHE_HASH_MOD` past `collide_a`.
        let target_id = collide_a + (ATOM_CACHE_HASH_MOD as u32);
        let mut collide_b = collide_a;
        for idx in 0..3000u32 {
            let candidate = atoms.intern(&format!("collide_cand_{idx}"));
            if candidate == target_id {
                collide_b = candidate;
                break;
            }
        }
        assert_eq!(
            (collide_a as usize) % ATOM_CACHE_HASH_MOD,
            (collide_b as usize) % ATOM_CACHE_HASH_MOD
        );
        assert_ne!(collide_a, collide_b);

        let topic_atom = atoms.intern("room:lobby");
        let event_atom = atoms.intern("new_msg");
        let mut sender_owner = RegionOwner::with_capacity(4096, 4096);
        let (msg1_ctrl, msg1_pay, large_pay, small_ctrl, small_pay) = sender_owner
            .with_heap_mut(|heap| {
                let c1 = heap.alloc_tuple(&[
                    RawWord::small(6),
                    RawWord::local_pid(0, 1, 10),
                    RawWord::atom(topic_atom),
                ]);
                let p1 = heap.alloc_tuple(&[
                    RawWord::atom(event_atom),
                    RawWord::atom(collide_a),
                    RawWord::atom(collide_a),
                    RawWord::atom(collide_b),
                ]);
                let big_bin = alloc_binary_raw(heap, &[0x3C; 200 * 1024]); // 200 KiB -> 4 fragments!
                let small_c = heap.alloc_tuple(&[RawWord::small(2), RawWord::atom(ATOM_OK)]);
                let small_p =
                    heap.alloc_tuple(&[RawWord::atom(topic_atom), RawWord::atom(event_atom)]);
                (c1, p1, big_bin, small_c, small_p)
            })
            .unwrap()
            .0;

        let mut framer = FragmentFramer::new();
        let mut reassembler = FragmentReassembler::new();

        // Message 1: teaches `dream@127.0.0.1`, `room:lobby`, `new_msg`, `collide_a`;
        // `collide_b` collides on slot and falls back inline without `DuplicateNewEntry`!
        let f1 = sender_owner
            .with_turn_read(msg1_ctrl, |read, _| {
                framer
                    .encode_dist_frames(
                        read,
                        msg1_ctrl,
                        Some(msg1_pay),
                        ctx,
                        EtfEncodeOpts::default(),
                    )
                    .unwrap()
            })
            .unwrap();
        assert_eq!(f1.len(), 1);
        assert_eq!(f1[0][0], ETF_VERSION_MAGIC);
        assert_eq!(f1[0][1], DIST_HEADER_TAG);
        assert!(f1[0].contains(&TAG_ATOM_CACHE_REF));
        assert!(framer.out_cache.misses >= 4);
        assert_eq!(framer.out_cache.hits, 0); // first message teaches; message 2 hits!

        // Message 2: same atoms hit `OutAtomCache` (`misses` does not grow for `topic_atom`/`event_atom`)!
        let misses_before = framer.out_cache.misses;
        let f2 = sender_owner
            .with_turn_read(small_ctrl, |read, _| {
                framer
                    .encode_dist_frames(
                        read,
                        small_ctrl,
                        Some(small_pay),
                        ctx,
                        EtfEncodeOpts::default(),
                    )
                    .unwrap()
            })
            .unwrap();
        assert_eq!(f2.len(), 1);
        assert!(f2[0].len() < f1[0].len());
        assert_eq!(framer.out_cache.misses, misses_before + 1); // only `ok` is new
        assert_eq!(framer.out_cache.hits, 2); // `topic_atom` and `event_atom` hit cache!

        // Decode f1 then f2 on receiver!
        let c1 = reassembler
            .push_frame(&f1[0], &atoms, false)
            .unwrap()
            .unwrap();
        // Each decoded control and payload term equals the one sent, as plain
        // external terms. Message 1's payload holds both colliding atoms.
        let same_as_sent = |sent: RawWord, slab: &DetachedEtfSlab, received: RawWord| {
            let sent_etf = sender_owner
                .with_turn_read(sent, |read, _| {
                    encode_etf_v131(
                        read,
                        sent,
                        &atoms,
                        &nodes,
                        &local_id,
                        EtfEncodeOpts::default(),
                    )
                    .unwrap()
                })
                .unwrap();
            let received_etf = encode_etf_v131(
                &slab.as_turn_read(),
                received,
                &atoms,
                &nodes,
                &local_id,
                EtfEncodeOpts::default(),
            )
            .unwrap();
            assert_eq!(sent_etf, received_etf);
        };
        let (slab1, d_c1, d_p1) = c1
            .decode_to_detached(true, ctx, EtfDecodeOpts::default())
            .unwrap();
        same_as_sent(msg1_ctrl, &slab1, d_c1);
        same_as_sent(msg1_pay, &slab1, d_p1.unwrap());
        drop(slab1);

        let c2 = reassembler
            .push_frame(&f2[0], &atoms, false)
            .unwrap()
            .unwrap();
        let (slab2, d_c2, d_p2) = c2
            .decode_to_detached(true, ctx, EtfDecodeOpts::default())
            .unwrap();
        same_as_sent(small_ctrl, &slab2, d_c2);
        same_as_sent(small_pay, &slab2, d_p2.unwrap());
        drop(slab2);

        // Large 200 KiB message -> 4 `DFLAG_FRAGMENTS` frames ('E', 'F', 'F', 'F'), each <= 64 KiB!
        // Plus introduce a brand-new atom ONLY in the large `'E'` header and reference it in an
        // interleaved `'D'` frame before `'F'` fragments finish!
        let interleaved_atom = atoms.intern("interleaved_hot_atom");
        let (large_ctrl, inter_ctrl) = sender_owner
            .with_heap_mut(|heap| {
                let lc = heap.alloc_tuple(&[
                    RawWord::small(2),
                    RawWord::local_pid(0, 1, 10),
                    RawWord::atom(interleaved_atom),
                ]);
                let ic = heap.alloc_tuple(&[RawWord::small(2), RawWord::atom(interleaved_atom)]);
                (lc, ic)
            })
            .unwrap()
            .0;

        let large_frames = sender_owner
            .with_turn_read(large_pay, |read, _| {
                framer
                    .encode_dist_frames(
                        read,
                        large_ctrl,
                        Some(large_pay),
                        ctx,
                        EtfEncodeOpts::default(),
                    )
                    .unwrap()
            })
            .unwrap();
        assert_eq!(large_frames.len(), 4);
        assert_eq!(large_frames[0][1], DIST_FRAG_HEADER_TAG);
        assert_eq!(large_frames[1][1], DIST_FRAG_CONT_TAG);
        assert_eq!(large_frames[2][1], DIST_FRAG_CONT_TAG);
        assert_eq!(large_frames[3][1], DIST_FRAG_CONT_TAG);
        for f in &large_frames {
            assert!(f.len() <= DIST_FRAGMENT_SIZE);
        }

        let inter_frames = sender_owner
            .with_turn_read(inter_ctrl, |read, _| {
                framer
                    .encode_dist_frames(read, inter_ctrl, None, ctx, EtfEncodeOpts::default())
                    .unwrap()
            })
            .unwrap();
        assert_eq!(inter_frames.len(), 1);

        // One fragmented message is in flight while an unrelated 'D' frame arrives.
        // The test writes the 4-byte length prefixes itself. Interleaved stream:
        // [Frag 'E'] + [0x00000000 Heartbeat] + [Frag 'F'(3)] + [Interleaved 'D'] + [Frag 'F'(2)] + [Frag 'F'(1)]!
        let mut interleaved_wire = Vec::new();
        let push_lp = |dst: &mut Vec<u8>, body: &[u8]| {
            dst.extend_from_slice(&(body.len() as u32).to_be_bytes());
            dst.extend_from_slice(body);
        };
        push_lp(&mut interleaved_wire, &large_frames[0]);
        interleaved_wire.extend_from_slice(&FragmentFramer::encode_heartbeat_tick());
        push_lp(&mut interleaved_wire, &large_frames[1]);
        push_lp(&mut interleaved_wire, &inter_frames[0]);
        push_lp(&mut interleaved_wire, &large_frames[2]);

        // Feed first chunk (before final 'F') -> interleaved 'D' must already be delivered!
        let (done_1, used_1) = reassembler
            .feed_length_prefixed_stream(&interleaved_wire, &atoms, false)
            .unwrap();
        assert_eq!(used_1, interleaved_wire.len());
        assert_eq!(reassembler.ticks_received, 1);
        assert_eq!(reassembler.inflight_count(), 1);
        assert_eq!(
            done_1.len(),
            1,
            "interleaved 'D' must deliver without HoL blocking!"
        );
        let (slab_inter, d_inter, _) = done_1[0]
            .decode_to_detached(false, ctx, EtfDecodeOpts::default())
            .unwrap();
        assert_eq!(
            slab_inter
                .as_turn_read()
                .tuple_element_1based(slab_inter.as_turn_read().brand(d_inter), 2)
                .unwrap()
                .as_atom(),
            Some(interleaved_atom)
        );
        drop(slab_inter);

        // Feed the final 'F' fragment. A partial frame consumes nothing; the caller
        // keeps the bytes and feeds the complete frame again.
        let mut final_wire = Vec::new();
        push_lp(&mut final_wire, &large_frames[3]);
        let (done_partial, used_partial) = reassembler
            .feed_length_prefixed_stream(&final_wire[..100], &atoms, false)
            .unwrap();
        assert!(done_partial.is_empty());
        assert_eq!(used_partial, 0);

        let (done_2, used_2) = reassembler
            .feed_length_prefixed_stream(&final_wire, &atoms, false)
            .unwrap();
        assert_eq!(used_2, final_wire.len());
        assert_eq!(reassembler.inflight_count(), 0);
        assert_eq!(done_2.len(), 1);

        let (slab_big, _ctrl_big, pay_big) = done_2[0]
            .decode_to_detached(true, ctx, EtfDecodeOpts::default())
            .unwrap();
        let big_w = pay_big.unwrap();
        assert_eq!(big_w.ptr_space(), SPACE_DETACHED);
        let big_read = slab_big.as_turn_read();
        let big_view =
            dreamvm_core_heap::binary::read_binary(&big_read, big_read.brand(big_w)).unwrap();
        assert_eq!(big_view.as_slice().len(), 200 * 1024);
        assert!(big_view.as_slice().iter().all(|&b| b == 0x3C));

        // Verify hot ScalarPair probes!
        let mut probe_buf = [0u8; 32];
        let enc_pair = encode_etf_fast_probe(RawWord::small(-123456), &mut probe_buf);
        assert_eq!(enc_pair.hi, 1);
        let dec_pair = decode_etf_fast_probe(&probe_buf[..enc_pair.lo as usize]);
        assert_eq!(dec_pair.lo, RawWord::small(-123456).0);
        assert_eq!(dec_pair.hi, enc_pair.lo);

        // Verify live `erl` accepts `encode_etf_v131` of `DetachedEtfSlab` too!
        let slab_etf = encode_etf_v131(
            &slab_big.as_turn_read(),
            big_w,
            &atoms,
            &nodes,
            &local_id,
            EtfEncodeOpts::default(),
        )
        .unwrap();
        assert_eq!(slab_etf.len(), 6 + 200 * 1024);
        let otp_sz = erl_eval_script(
            "io:format(\"~p\", [byte_size(binary_to_term(<<131,109,204800:32, (binary:copy(<<16#3C>>, 204800))/binary>>))])",
        );
        assert_eq!(otp_sz, "204800");
    }

    // OriginAlloc zero-byte leak check across Processes and Binary!
    assert_eq!(Processes::live_bytes(), 0);
    assert_eq!(Binary::live_bytes(), 0);
}

#[test]
fn regression_dual_arena_flatmap_key_val_order_rank3_to_6_cmp_and_equal_nested_maps() {
    let _guard = ORIGIN_TEST_GATE.read().unwrap();

    let atoms = AtomTable::with_bootstrap();
    // Term order reads node names from the VM's node table, as a VM attaches it.
    let nodes = std::sync::Arc::new(NodeIdentityTable::new());
    atoms.attach_node_table(std::sync::Arc::clone(&nodes));
    let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);

    // Deliberately intern `z` BEFORE `a` so `AtomId(z) < AtomId(a)` while UTF-8 `"a" < "z"`!
    let z_atom = atoms.intern("zz_first_interned");
    let a_atom = atoms.intern("aa_second_interned");
    assert!(
        z_atom < a_atom,
        "z_atom must have smaller AtomId than a_atom to exercise immediate_key_cmp vs UTF-8 order"
    );

    let otp_flatmap_bytes = eval_erl_hex(
        "term_to_binary(#{ \
            zz_first_interned => 100, \
            aa_second_interned => 200, \
            1 => 300, \
            1.0 => 400, \
            -0.0 => 500, \
            0.0 => 600 \
        }, [deterministic])",
    );

    // 1. MAJOR-1: Decode into BOTH HeapMut and DetachedEtfSlab; verify lookups and re-encoding!
    let (slab, _) = decode_etf_v131_to_detached(
        &otp_flatmap_bytes,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    {
        let read = slab.as_turn_read();
        assert_eq!(
            dreamvm_core_heap::term_cmp::map_get_general(
                &read,
                None,
                slab.root,
                RawWord::atom(z_atom),
                None
            )
            .unwrap(),
            Some(RawWord::small(100))
        );
        assert_eq!(
            dreamvm_core_heap::term_cmp::map_get_general(
                &read,
                None,
                slab.root,
                RawWord::atom(a_atom),
                None
            )
            .unwrap(),
            Some(RawWord::small(200))
        );
        assert_eq!(
            dreamvm_core_heap::term_cmp::map_get_general(
                &read,
                None,
                slab.root,
                RawWord::small(1),
                None
            )
            .unwrap(),
            Some(RawWord::small(300))
        );
    }

    let mut owner = RegionOwner::with_capacity(2048, 2048);
    let ((dec_heap, f_one, f_neg_z, f_pos_z), _) = owner
        .with_heap_mut(|heap| {
            let dec = decode_etf_v131_to_heap(
                &otp_flatmap_bytes,
                heap,
                &atoms,
                &nodes,
                &local_id,
                None,
                EtfDecodeOpts::default(),
            )
            .unwrap();
            assert_eq!(
                dreamvm_core_heap::flatmap::flatmap_or_hamt_get_in_heap(
                    heap,
                    None,
                    dec.root,
                    RawWord::atom(z_atom),
                )
                .unwrap(),
                RawWord::small(100)
            );
            assert_eq!(
                dreamvm_core_heap::flatmap::flatmap_or_hamt_get_in_heap(
                    heap,
                    None,
                    dec.root,
                    RawWord::atom(a_atom),
                )
                .unwrap(),
                RawWord::small(200)
            );
            assert_eq!(
                dreamvm_core_heap::flatmap::flatmap_or_hamt_get_in_heap(
                    heap,
                    None,
                    dec.root,
                    RawWord::small(1),
                )
                .unwrap(),
                RawWord::small(300)
            );
            let f_one = heap.alloc_float(1.0);
            let f_neg_z = heap.alloc_float(-0.0);
            let f_pos_z = heap.alloc_float(0.0);

            let reenc = encode_etf_v131(
                heap,
                dec.root,
                &atoms,
                &nodes,
                &local_id,
                EtfEncodeOpts {
                    deterministic: true,
                    local: false,
                },
            )
            .unwrap();
            assert_eq!(reenc, otp_flatmap_bytes);
            (dec, f_one, f_neg_z, f_pos_z)
        })
        .unwrap();
    owner
        .with_turn_read(dec_heap.root, |read, _| {
            assert_eq!(
                dreamvm_core_heap::term_cmp::map_get_general(
                    read,
                    None,
                    dec_heap.root,
                    RawWord::atom(z_atom),
                    None,
                )
                .unwrap(),
                Some(RawWord::small(100))
            );
            assert_eq!(
                dreamvm_core_heap::term_cmp::map_get_general(
                    read,
                    None,
                    dec_heap.root,
                    RawWord::atom(a_atom),
                    None,
                )
                .unwrap(),
                Some(RawWord::small(200))
            );
            assert_eq!(
                dreamvm_core_heap::term_cmp::map_get_general(
                    read,
                    None,
                    dec_heap.root,
                    f_one,
                    None
                )
                .unwrap(),
                Some(RawWord::small(400))
            );
            assert_eq!(
                dreamvm_core_heap::term_cmp::map_get_general(
                    read,
                    None,
                    dec_heap.root,
                    f_neg_z,
                    None
                )
                .unwrap(),
                Some(RawWord::small(500))
            );
            assert_eq!(
                dreamvm_core_heap::term_cmp::map_get_general(
                    read,
                    None,
                    dec_heap.root,
                    f_pos_z,
                    None
                )
                .unwrap(),
                Some(RawWord::small(600))
            );
        })
        .unwrap();

    // 2. MAJOR-2: Rank 3..=6 (`Ref`, `Export`, `Port`, `Pid`) deterministic map order vs OTP 29,
    //    `[RefA, RefB, RefA]` duplicate-key rejection, and heap-address-independent `beam_eq_exact_in_source`!
    let otp_rank3_to_6_det = eval_erl_hex(
        "begin \
            MkRef = fun(N, Cr, I0, I1, I2) -> \
                NB = list_to_binary(N), NL = byte_size(NB), \
                binary_to_term(<<131, 90, 3:16, 119, NL:8, NB/binary, Cr:32, I0:32, I1:32, I2:32>>) \
            end, \
            MkPort = fun(N, Cr, Id) -> \
                NB = list_to_binary(N), NL = byte_size(NB), \
                binary_to_term(<<131, 120, 119, NL:8, NB/binary, Id:64, Cr:32>>) \
            end, \
            MkPid = fun(N, Cr, Id, Ser) -> \
                NB = list_to_binary(N), NL = byte_size(NB), \
                binary_to_term(<<131, 88, 119, NL:8, NB/binary, Id:32, Ser:32, Cr:32>>) \
            end, \
            M = #{ \
                MkRef(\"z@h\", 1, 1, 1, 1) => r1, \
                MkRef(\"nonode@nohost\", 0, 5, 2, 1) => r2, \
                MkRef(\"nonode@nohost\", 0, 1, 9, 1) => r3, \
                MkRef(\"a@h\", 2, 9, 9, 9) => r4, \
                (fun lists:seq/3) => e1, \
                (fun lists:seq/2) => e2, \
                (fun erlang:abs/1) => e3, \
                MkPort(\"z@h\", 1, 10) => p1, \
                MkPort(\"nonode@nohost\", 0, 20) => p2, \
                MkPort(\"nonode@nohost\", 0, 5) => p3, \
                MkPid(\"a@h\", 1, 9, 5) => pid1, \
                MkPid(\"z@h\", 9, 1, 2) => pid2, \
                MkPid(\"nonode@nohost\", 0, 3, 2) => pid3 \
            }, \
            term_to_binary(M, [deterministic]) \
        end",
    );

    let (slab_r36, _) = decode_etf_v131_to_detached(
        &otp_rank3_to_6_det,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    assert_eq!(
        encode_etf_v131(
            &slab_r36.as_turn_read(),
            slab_r36.root,
            &atoms,
            &nodes,
            &local_id,
            EtfEncodeOpts {
                deterministic: true,
                local: false,
            },
        )
        .unwrap(),
        otp_rank3_to_6_det
    );

    owner
        .with_heap_mut(|heap| {
            let dec = decode_etf_v131_to_heap(
                &otp_rank3_to_6_det,
                heap,
                &atoms,
                &nodes,
                &local_id,
                None,
                EtfDecodeOpts::default(),
            )
            .unwrap();
            assert_eq!(
                encode_etf_v131(
                    heap,
                    dec.root,
                    &atoms,
                    &nodes,
                    &local_id,
                    EtfEncodeOpts {
                        deterministic: true,
                        local: false,
                    },
                )
                .unwrap(),
                otp_rank3_to_6_det
            );

            // Heap-address-independent `beam_eq_exact_in_source` on Ref-keyed maps allocated in reverse order!
            let alloc_lref = |h: &mut dreamvm_core_heap::HeapMut<'_>, id0: u32, id2: u32| {
                let hdr = RawWord(HeaderWord::new(HeaderSubtag::LocalRef, 0, u64::from(id2)).0);
                let top = h.young_top;
                h.young[top] = hdr;
                h.young[top + 1] = RawWord(u64::from(id0));
                h.young_top = top + 2;
                RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
            };
            let ra_1 = alloc_lref(heap, 10, 1);
            let rb_1 = alloc_lref(heap, 20, 2);
            let map1 = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                heap,
                &[(ra_1, RawWord::small(1)), (rb_1, RawWord::small(2))],
            )
            .unwrap();

            // Allocate in opposite heap order (`rb_2` at lower address than `ra_2`)!
            let rb_2 = alloc_lref(heap, 20, 2);
            let ra_2 = alloc_lref(heap, 10, 1);
            let map2 = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                heap,
                &[(rb_2, RawWord::small(2)), (ra_2, RawWord::small(1))],
            )
            .unwrap();
            assert!(beam_eq_exact_in_source(heap, None, map1, map2));

            // 3. MAJOR-3: Equal >=2-key maps in `beam_cmp_in_source` MUST return `Ordering::Equal`!
            let m_eq_a = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                heap,
                &[
                    (RawWord::atom(z_atom), RawWord::small(1)),
                    (RawWord::atom(a_atom), RawWord::small(2)),
                ],
            )
            .unwrap();
            let m_eq_b = dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                heap,
                &[
                    (RawWord::atom(a_atom), RawWord::small(2)),
                    (RawWord::atom(z_atom), RawWord::small(1)),
                ],
            )
            .unwrap();
            assert_ne!(m_eq_a, m_eq_b);
            assert_eq!(
                beam_cmp_in_source(heap, Some(&atoms), m_eq_a, m_eq_b, true),
                core::cmp::Ordering::Equal
            );
        })
        .unwrap();

    // Non-adjacent duplicate `[RefA, RefB, RefA]`, `[ExportA, ExportB, ExportA]`, and
    // `[#{a=>1,b=>2}, #{c=>3,d=>4}, #{b=>2,a=>1}]` in MAP_EXT MUST all fail with `BadArg`!
    let make_ref_wire = |id0: u32| -> Vec<u8> {
        let mut v = vec![TAG_NEWER_REFERENCE_EXT, 0, 3, TAG_SMALL_ATOM_UTF8_EXT, 3];
        v.extend_from_slice(b"n@h");
        v.extend_from_slice(&1u32.to_be_bytes());
        v.extend_from_slice(&id0.to_be_bytes());
        v.extend_from_slice(&0u32.to_be_bytes());
        v.extend_from_slice(&0u32.to_be_bytes());
        v
    };
    let mut dup_ref_map = vec![ETF_VERSION_MAGIC, TAG_MAP_EXT, 0, 0, 0, 3];
    dup_ref_map.extend_from_slice(&make_ref_wire(11));
    dup_ref_map.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 1]);
    dup_ref_map.extend_from_slice(&make_ref_wire(22));
    dup_ref_map.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 2]);
    dup_ref_map.extend_from_slice(&make_ref_wire(11));
    dup_ref_map.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 3]);

    let make_exp_wire = |fn_ch: u8| -> Vec<u8> {
        vec![
            TAG_EXPORT_EXT,
            TAG_SMALL_ATOM_UTF8_EXT,
            1,
            b'm',
            TAG_SMALL_ATOM_UTF8_EXT,
            1,
            fn_ch,
            TAG_SMALL_INTEGER_EXT,
            1,
        ]
    };
    let mut dup_exp_map = vec![ETF_VERSION_MAGIC, TAG_MAP_EXT, 0, 0, 0, 3];
    dup_exp_map.extend_from_slice(&make_exp_wire(b'f'));
    dup_exp_map.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 1]);
    dup_exp_map.extend_from_slice(&make_exp_wire(b'g'));
    dup_exp_map.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 2]);
    dup_exp_map.extend_from_slice(&make_exp_wire(b'f'));
    dup_exp_map.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 3]);

    let make_2key_map_wire = |k1: u8, v1: u8, k2: u8, v2: u8| -> Vec<u8> {
        vec![
            TAG_MAP_EXT,
            0,
            0,
            0,
            2,
            TAG_SMALL_ATOM_UTF8_EXT,
            1,
            k1,
            TAG_SMALL_INTEGER_EXT,
            v1,
            TAG_SMALL_ATOM_UTF8_EXT,
            1,
            k2,
            TAG_SMALL_INTEGER_EXT,
            v2,
        ]
    };
    let mut dup_nested_map = vec![ETF_VERSION_MAGIC, TAG_MAP_EXT, 0, 0, 0, 3];
    dup_nested_map.extend_from_slice(&make_2key_map_wire(b'a', 1, b'b', 2));
    dup_nested_map.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 10]);
    dup_nested_map.extend_from_slice(&make_2key_map_wire(b'c', 3, b'd', 4));
    dup_nested_map.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 20]);
    dup_nested_map.extend_from_slice(&make_2key_map_wire(b'b', 2, b'a', 1));
    dup_nested_map.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, 30]);

    for bad_wire in [&dup_ref_map, &dup_exp_map, &dup_nested_map] {
        assert_eq!(
            decode_etf_v131_to_detached(
                bad_wire,
                &atoms,
                &nodes,
                &local_id,
                None,
                EtfDecodeOpts::default()
            )
            .err(),
            Some(EtfDecodeErr::BadArg)
        );
        owner
            .with_heap_mut(|heap| {
                assert_eq!(
                    decode_etf_v131_to_heap(
                        bad_wire,
                        heap,
                        &atoms,
                        &nodes,
                        &local_id,
                        None,
                        EtfDecodeOpts::default()
                    )
                    .err(),
                    Some(EtfDecodeErr::BadArg)
                );
            })
            .unwrap();
    }
}

#[test]
fn regression_atom_255_cap_unsplit_dist_ctrl_probe_bounds_rollback_and_safe_high_bit_ids() {
    let _guard = ORIGIN_TEST_GATE.read().unwrap();
    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "dream_safe@127.0.0.1", 7);
    let ctx = EtfContext {
        atoms: &atoms,
        nodes: &nodes,
        local_id: &local_id,
        cold_table: None,
    };

    // 1. MINOR-1: MAX_ATOM_CHARACTERS = 255 on UTF-8, Latin-1 ATOM_EXT, and DIST_HEADER long_atoms
    assert_eq!(MAX_ATOM_CHARACTERS, 255);
    let utf8_255 = "å".repeat(255); // 510 UTF-8 bytes, 255 chars -> OK!
    let mut ok_utf8_wire = vec![ETF_VERSION_MAGIC, TAG_ATOM_UTF8_EXT];
    ok_utf8_wire.extend_from_slice(&(utf8_255.len() as u16).to_be_bytes());
    ok_utf8_wire.extend_from_slice(utf8_255.as_bytes());
    assert!(
        decode_etf_v131_to_detached(
            &ok_utf8_wire,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .is_ok()
    );

    let utf8_256 = "a".repeat(256); // 256 chars -> BadArg!
    let mut bad_utf8_wire = vec![ETF_VERSION_MAGIC, TAG_ATOM_UTF8_EXT, 1, 0];
    bad_utf8_wire.extend_from_slice(utf8_256.as_bytes());
    assert_eq!(
        decode_etf_v131_to_detached(
            &bad_utf8_wire,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );

    let mut bad_latin1_wire = vec![ETF_VERSION_MAGIC, TAG_ATOM_EXT, 1, 0];
    bad_latin1_wire.extend_from_slice(&[b'x'; 256]);
    assert_eq!(
        decode_etf_v131_to_detached(
            &bad_latin1_wire,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default()
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );

    // DIST_HEADER `long_atoms`: 200-char (400-byte) UTF-8 succeeds; 256-char fails with BadArg!
    let mut in_cache = InAtomCache::new();
    let utf8_200 = "å".repeat(200);
    let mut ok_dist_hdr = vec![1u8, 0x18, 0x00]; // n=1, nibble0=0x8 (new, cix_hi=0), nibble1=0x1 (long_atoms=true), cix_lo=0
    ok_dist_hdr.extend_from_slice(&(utf8_200.len() as u16).to_be_bytes());
    ok_dist_hdr.extend_from_slice(utf8_200.as_bytes());
    assert!(decode_dist_atom_cache_section(&ok_dist_hdr, &atoms, &mut in_cache, false).is_ok());

    let mut bad_dist_hdr = vec![1u8, 0x18, 0x01, 1, 0]; // cix=1, len=256
    bad_dist_hdr.extend_from_slice(&[b'z'; 256]);
    assert_eq!(
        decode_dist_atom_cache_section(&bad_dist_hdr, &atoms, &mut in_cache, false).err(),
        Some(EtfDecodeErr::BadArg)
    );

    // 2. MINOR-2: FragmentFramer never splits `ctrl` across `'E'` and `'F'` fragments!
    let mut owner = RegionOwner::with_capacity(2048, 2048);
    let (big_ctrl, big_pay) = owner
        .with_heap_mut(|heap| {
            let c_bin = alloc_binary_raw(heap, &[0x41; 320]);
            let ctrl = heap.alloc_tuple2(RawWord::small(2), c_bin);
            let pay = alloc_binary_raw(heap, &[0x42; 700]);
            (ctrl, pay)
        })
        .unwrap()
        .0;
    let mut tiny_framer = FragmentFramer::with_fragment_size(256);
    let frags = owner
        .with_turn_read(big_ctrl, |read, _| {
            tiny_framer
                .encode_dist_frames(read, big_ctrl, Some(big_pay), ctx, EtfEncodeOpts::default())
                .unwrap()
        })
        .unwrap();
    assert!(frags.len() >= 2);
    assert_eq!(frags[0][1], DIST_FRAG_HEADER_TAG);
    // Verify the `'E'` frame alone contains the entire `ctrl` term without truncation!
    {
        let mut check_cache = InAtomCache::new();
        let (attab, hdr_used) =
            decode_dist_atom_cache_section(&frags[0][18..], &atoms, &mut check_cache, false)
                .unwrap();
        let first_body = &frags[0][18 + hdr_used..];
        owner
            .with_heap_mut(|heap| {
                let (decoded_ctrl, _) = decode_dist_body_to_heap(
                    first_body,
                    &attab,
                    false,
                    heap,
                    ctx,
                    EtfDecodeOpts::default(),
                    None,
                )
                .unwrap();
                assert!(beam_eq_exact_in_source(heap, None, decoded_ctrl, big_ctrl));
            })
            .unwrap();
    }

    // 3. MINOR-3: `encode_etf_fast_probe` never mutates `out` on unsupported tag or short buffer!
    let mut sentinel = [0xAAu8; 6];
    let p_atom = encode_etf_fast_probe(RawWord::atom(ATOM_OK), &mut sentinel);
    assert_eq!(p_atom.hi, 0);
    assert_eq!(sentinel, [0xAAu8; 6]);

    let p_short_i32 = encode_etf_fast_probe(RawWord::small(1_000), &mut sentinel[..5]);
    assert_eq!(p_short_i32.hi, 0);
    assert_eq!(sentinel, [0xAAu8; 6]);

    let p_short_big = encode_etf_fast_probe(RawWord::small(SMALL_MAX), &mut sentinel);
    assert_eq!(p_short_big.hi, 0);
    assert_eq!(sentinel, [0xAAu8; 6]);

    // 4. MINOR-4a: Mid-decode `Err` rolls back `HeapMut` (`young_top` & `overflow`) and `DetachedEtfSlab`!
    let bad_4tuple_wire = [
        ETF_VERSION_MAGIC,
        TAG_SMALL_TUPLE_EXT,
        4,
        70,
        0x3F,
        0xF0,
        0,
        0,
        0,
        0,
        0,
        0, // 1.0 (allocates float!)
        TAG_SMALL_TUPLE_EXT,
        2,
        TAG_SMALL_INTEGER_EXT,
        1,
        TAG_SMALL_INTEGER_EXT,
        2, // {1, 2} (allocates tuple!)
        109,
        0,
        0,
        0,
        5,
        b'h',
        b'e',
        b'l',
        b'l',
        b'o', // <<"hello">> (allocates heap bin!)
        TAG_MAP_EXT,
        0,
        0,
        0,
        2,
        TAG_SMALL_INTEGER_EXT,
        7,
        TAG_SMALL_INTEGER_EXT,
        1,
        TAG_SMALL_INTEGER_EXT,
        7,
        TAG_SMALL_INTEGER_EXT,
        2, // duplicate map key -> Err(BadArg)!
    ];
    let mut rb_owner = RegionOwner::with_capacity(4, 16); // tiny young so elements also spill into overflow!
    rb_owner
        .with_heap_mut(|heap| {
            let pre_keep = heap.alloc_tuple2(RawWord::small(11), RawWord::small(22));
            let top_before = heap.young_top;
            let ov_before = heap.overflow.as_ref().map(|o| o.words.len());
            assert_eq!(
                decode_etf_v131_to_heap(
                    &bad_4tuple_wire,
                    heap,
                    &atoms,
                    &nodes,
                    &local_id,
                    None,
                    EtfDecodeOpts::default(),
                )
                .err(),
                Some(EtfDecodeErr::BadArg)
            );
            assert_eq!(heap.young_top, top_before);
            assert_eq!(heap.overflow.as_ref().map(|o| o.words.len()), ov_before);
            let _ = pre_keep;
        })
        .unwrap();

    let mut slab = DetachedEtfSlab::new();
    let ok_elem = [ETF_VERSION_MAGIC, TAG_SMALL_INTEGER_EXT, 99];
    decode_etf_v131_to_detached_into(
        &ok_elem,
        &mut slab,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .unwrap();
    let slab_len_before = slab.words.len();
    let slab_root_before = slab.root;
    assert_eq!(
        decode_etf_v131_to_detached_into(
            &bad_4tuple_wire,
            &mut slab,
            &atoms,
            &nodes,
            &local_id,
            None,
            EtfDecodeOpts::default(),
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );
    assert_eq!(slab.words.len(), slab_len_before);
    assert_eq!(slab.root, slab_root_before);

    // 5. MINOR-4b: `opts.safe == true` MUST NOT intern into `NodeIdentityTable` on high-bit local PID/Port!
    let safe_opts = EtfDecodeOpts {
        safe: true,
        ..EtfDecodeOpts::default()
    };
    let node_bytes = local_id.node_name.as_bytes();
    let mut high_bit_local_pid = vec![
        ETF_VERSION_MAGIC,
        TAG_NEW_PID_EXT,
        TAG_SMALL_ATOM_UTF8_EXT,
        node_bytes.len() as u8,
    ];
    high_bit_local_pid.extend_from_slice(node_bytes);
    high_bit_local_pid.extend_from_slice(&1u32.to_be_bytes());
    high_bit_local_pid.extend_from_slice(&0xFF00_0001u32.to_be_bytes()); // serial >> 24 != 0!
    high_bit_local_pid.extend_from_slice(&local_id.creation.to_be_bytes());
    assert_eq!(
        decode_etf_v131_to_detached(
            &high_bit_local_pid,
            &atoms,
            &nodes,
            &local_id,
            None,
            safe_opts
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );
    assert!(nodes.resolve(dreamvm_core_word::NodeSlot(0)).is_none());

    let mut high_bit_local_port = vec![
        ETF_VERSION_MAGIC,
        TAG_V4_PORT_EXT,
        TAG_SMALL_ATOM_UTF8_EXT,
        node_bytes.len() as u8,
    ];
    high_bit_local_port.extend_from_slice(node_bytes);
    high_bit_local_port.extend_from_slice(&(1u64 << 58).to_be_bytes()); // port_id >> 56 != 0!
    high_bit_local_port.extend_from_slice(&local_id.creation.to_be_bytes());
    assert_eq!(
        decode_etf_v131_to_detached(
            &high_bit_local_port,
            &atoms,
            &nodes,
            &local_id,
            None,
            safe_opts
        )
        .err(),
        Some(EtfDecodeErr::BadArg)
    );
    assert!(nodes.resolve(dreamvm_core_word::NodeSlot(0)).is_none());
}

/// OTP decodes an export with any non-negative integer arity, creating its export
/// stub, and re-encodes an arity above 255 as `INTEGER_EXT` (`dec_term` and
/// `enc_term` `EXPORT_EXT`).
#[test]
fn otp29_export_ext_with_an_arity_above_255_round_trips() {
    let _guard = ORIGIN_TEST_GATE.read().unwrap();

    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
    let wide = [
        131,
        TAG_EXPORT_EXT,
        100,
        0,
        1,
        b'm',
        100,
        0,
        1,
        b'f',
        98,
        0,
        0,
        1,
        0,
    ];
    let otp_reencoded = erl_roundtrip_etf(&wide, true);

    let (slab, used) = decode_etf_v131_to_detached(
        &wide,
        &atoms,
        &nodes,
        &local_id,
        None,
        EtfDecodeOpts::default(),
    )
    .expect("an arity above 255 decodes");
    assert_eq!(used, wide.len());
    let reencoded = encode_etf_v131(
        &slab.as_turn_read(),
        slab.root,
        &atoms,
        &nodes,
        &local_id,
        EtfEncodeOpts::default(),
    )
    .unwrap();
    assert_eq!(reencoded, otp_reencoded);
}
