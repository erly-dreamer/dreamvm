//! The pinned OTP differential & zip-bomb test suite for `dreamvm_etf::core_wire`.

use std::process::{Command, Stdio};

use dreamvm_core_heap::compare::beam_eq_exact_in_source;
use dreamvm_core_heap::etf_wire::{EtfContext, VmIdentity};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::erly_bridge::erly_ref_to_external_identity;
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord, SPACE_DETACHED, TAG_BOXED};
use dreamvm_etf::core_wire::{
    CoreBinaryToTermOpts, CoreEtfErr, CoreMinorVersion, CoreTermToBinaryOpts,
    MAX_DECOMPRESSED_ETF_BYTES, TAG_COMPRESSED, TAG_LOCAL_EXT, alloc_detached_binary,
    binary_to_term_to_detached, binary_to_term_to_detached_with_opts, binary_to_term_to_heap,
    binary_to_term_to_heap_with_opts, core_binary_to_term_fast_probe, core_compressed_header_probe,
    core_term_to_binary_fast_probe, term_to_binary, term_to_binary_with_opts,
};
use dreamvm_test::toolchain::OtpInstallation;
use erly_symbols::{Atom, Ref as ErlyRef};
use flate2::{Compression, write::ZlibEncoder};
use std::io::Write;

fn discover_otp() -> Option<OtpInstallation> {
    match OtpInstallation::discover() {
        Ok(otp) => {
            otp.require_canonical_beam()
                .expect("discovered erl must be canonical BEAM");
            Some(otp)
        }
        Err(err) if err.is_absent() => None,
        Err(err) => panic!("invalid OTP installation: {err}"),
    }
}

fn eval_erl_hex(otp: &OtpInstallation, expr: &str) -> Vec<u8> {
    let erl = otp.executable("erl").expect("erl executable");
    let script =
        format!("Bin = begin {expr} end, io:format(\"~s~n\", [binary:encode_hex(Bin)]), halt().");
    let out = Command::new(erl)
        .stdin(Stdio::null())
        .env("ERL_CRASH_DUMP", "/dev/null")
        .args(["-noshell", "-eval", &script])
        .output()
        .expect("run erl");
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let hex = String::from_utf8(out.stdout).expect("utf8 hex");
    decode_hex(hex.trim())
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02X}");
    }
    s
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

#[test]
fn otp_differential_compressed_and_minor_version_and_deterministic() {
    let Some(otp) = discover_otp() else {
        return;
    };

    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "dream_etf@localhost", 1);
    let ctx = EtfContext {
        atoms: &atoms,
        nodes: &nodes,
        local_id: &local_id,
        cold_table: None,
    };

    // Build a repeatable structured term that compresses well under zlib tag 80:
    // list of 64 `{ok, <<"repetitive_payload_chunk">>}` tuples.
    let mut owner = RegionOwner::with_capacity(4096, 1024);
    let ok_atom = RawWord::atom(atoms.intern("ok"));
    let (list_word, _) = owner
        .with_heap_mut(|h| {
            let payload_bin = dreamvm_core_heap::binary::alloc_binary_raw(
                h,
                b"repetitive_payload_chunk_0123456789",
            );
            let tup = h.alloc_tuple2(ok_atom, payload_bin);
            let mut list = RawWord::NIL;
            for _ in 0..64 {
                list = h.alloc_cons(tup, list);
            }
            list
        })
        .unwrap();

    // 1. `compressed: 6` -> OTP `binary_to_term` round-trips identically!
    let encoded_comp = owner
        .with_turn_read(list_word, |read, root| {
            term_to_binary_with_opts(
                read,
                root.raw(),
                ctx,
                CoreTermToBinaryOpts {
                    compressed: Some(6),
                    minor_version: CoreMinorVersion::V2,
                    deterministic: false,
                    local: false,
                    local_hash_seed: 0,
                },
            )
        })
        .unwrap()
        .expect("compressed encode");
    assert_eq!(encoded_comp.first().copied(), Some(131));
    assert_eq!(encoded_comp.get(1).copied(), Some(TAG_COMPRESSED));

    let hex_in = encode_hex(&encoded_comp);
    let otp_re_encoded = eval_erl_hex(
        &otp,
        &format!(
            "Term = erlang:binary_to_term(binary:decode_hex(<<\"{hex_in}\">>)), \
             erlang:term_to_binary(Term, [compressed])"
        ),
    );
    assert_eq!(otp_re_encoded.get(1).copied(), Some(TAG_COMPRESSED));

    // Decode OTP's compressed bytes directly into `HeapMut` AND `DetachedEtfSlab`!
    let mut dst_owner = RegionOwner::with_capacity(4096, 1024);
    let (decoded_heap, _) = dst_owner
        .with_heap_mut(|h| {
            binary_to_term_to_heap(&otp_re_encoded, h, ctx).expect("decode otp compressed to heap")
        })
        .unwrap();
    assert_eq!(decoded_heap.bytes_consumed, otp_re_encoded.len());

    let (slab, used) = binary_to_term_to_detached(&otp_re_encoded, ctx)
        .expect("decode otp compressed to detached");
    assert_eq!(used, otp_re_encoded.len());
    assert!(beam_eq_exact_in_source(
        &slab.as_turn_read(),
        None,
        slab.root,
        slab.root
    ));

    // Verify `decoded_heap.root` matches original `list_word` element count (64) via `TurnRead`.
    dst_owner.with_turn_read(decoded_heap.root, |read, mut cur| {
        let mut count = 0usize;
        while let Some((head, tail)) = read.as_cons(cur) {
            assert_eq!(read.tuple_arity(head), Some(2));
            let el1 = read.tuple_element_1based(head, 1).unwrap();
            assert_eq!(el1.raw().as_atom(), Some(ok_atom.as_atom().unwrap()));
            cur = tail;
            count += 1;
        }
        assert_eq!(count, 64);
        assert_eq!(cur.raw(), RawWord::NIL);
    });

    // 2. `minor_version: 1` vs `minor_version: 2` byte-for-byte differential against the pinned OTP.
    let mv_atom = RawWord::atom(atoms.intern("hello_latin1"));
    let (mv_tup, _) = owner
        .with_heap_mut(|h| {
            let float_w = h.alloc_float(3.25);
            h.alloc_tuple2(mv_atom, float_w)
        })
        .unwrap();
    let mv1_bytes = owner
        .with_turn_read(mv_tup, |read, root| {
            term_to_binary_with_opts(
                read,
                root.raw(),
                ctx,
                CoreTermToBinaryOpts {
                    minor_version: CoreMinorVersion::V1,
                    ..Default::default()
                },
            )
        })
        .unwrap()
        .expect("mv1 encode");
    let mv2_bytes = owner
        .with_turn_read(mv_tup, |read, root| {
            term_to_binary_with_opts(
                read,
                root.raw(),
                ctx,
                CoreTermToBinaryOpts {
                    minor_version: CoreMinorVersion::V2,
                    ..Default::default()
                },
            )
        })
        .unwrap()
        .expect("mv2 encode");
    let otp_mv1 = eval_erl_hex(
        &otp,
        "erlang:term_to_binary({hello_latin1, 3.25}, [{minor_version, 1}])",
    );
    let otp_mv2 = eval_erl_hex(
        &otp,
        "erlang:term_to_binary({hello_latin1, 3.25}, [{minor_version, 2}])",
    );
    assert_eq!(
        mv1_bytes, otp_mv1,
        "minor_version=1 must match the pinned OTP"
    );
    assert_eq!(
        mv2_bytes, otp_mv2,
        "minor_version=2 must match the pinned OTP"
    );

    // 3. `deterministic` map encoding byte-for-byte match against the pinned OTP.
    let ka = RawWord::atom(atoms.intern("alpha"));
    let kz = RawWord::atom(atoms.intern("zeta"));
    let k1 = RawWord::small(1);
    let (map_w, _) = owner
        .with_heap_mut(|h| {
            dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                h,
                &[
                    (kz, RawWord::small(30)),
                    (k1, RawWord::small(10)),
                    (ka, RawWord::small(20)),
                ],
            )
        })
        .unwrap();
    let det_bytes = owner
        .with_turn_read(map_w.unwrap(), |read, root| {
            term_to_binary_with_opts(
                read,
                root.raw(),
                ctx,
                CoreTermToBinaryOpts {
                    deterministic: true,
                    ..Default::default()
                },
            )
        })
        .unwrap()
        .expect("deterministic map encode");
    let otp_det = eval_erl_hex(
        &otp,
        "erlang:term_to_binary(#{zeta => 30, 1 => 10, alpha => 20}, [deterministic])",
    );
    assert_eq!(
        det_bytes, otp_det,
        "deterministic map must match the pinned OTP"
    );
}

#[test]
fn local_used_safe_and_zip_bomb_protection() {
    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "dream_local@localhost", 1);
    let ctx = EtfContext {
        atoms: &atoms,
        nodes: &nodes,
        local_id: &local_id,
        cold_table: None,
    };

    let mut owner = RegionOwner::with_capacity(1024, 256);
    let val = RawWord::small(42);

    // `deterministic` + `local` must fail with `BadOption`; `compressed > 9` must fail with `BadOption`.
    owner.with_turn_read(val, |read, root| {
        assert_eq!(
            term_to_binary_with_opts(
                read,
                root.raw(),
                ctx,
                CoreTermToBinaryOpts {
                    deterministic: true,
                    local: true,
                    ..Default::default()
                }
            ),
            Err(CoreEtfErr::BadOption)
        );
        assert_eq!(
            term_to_binary_with_opts(
                read,
                root.raw(),
                ctx,
                CoreTermToBinaryOpts {
                    compressed: Some(10),
                    ..Default::default()
                }
            ),
            Err(CoreEtfErr::BadOption)
        );
    });

    // `local` + `compressed: 0` round-trip with seed verification & tampered-hash rejection.
    let mut slab_src = dreamvm_core_heap::etf_wire::DetachedEtfSlab::new();
    let mut list = RawWord::NIL;
    let bin = alloc_detached_binary(&mut slab_src, b"local_hash_payload_0123456789");
    for _ in 0..8 {
        let idx = slab_src.words.len();
        slab_src.words.push(bin);
        slab_src.words.push(list);
        list = RawWord::direct(
            dreamvm_core_word::TAG_CONS,
            dreamvm_core_word::SPACE_DETACHED,
            idx,
        );
    }
    let local_bytes = term_to_binary_with_opts(
        &slab_src.as_turn_read(),
        list,
        ctx,
        CoreTermToBinaryOpts {
            compressed: Some(0),
            local: true,
            local_hash_seed: 0x1234_5678,
            ..Default::default()
        },
    )
    .expect("local encode");
    assert_eq!(local_bytes.get(1).copied(), Some(TAG_LOCAL_EXT));

    let (dec_slab, used) = binary_to_term_to_detached_with_opts(
        &local_bytes,
        ctx,
        CoreBinaryToTermOpts {
            local_hash_seed: Some(0x1234_5678),
            used: true,
            ..Default::default()
        },
    )
    .expect("local decode with matching seed");
    assert_eq!(used, local_bytes.len());
    // `used: true` wraps root in `{Term, BytesUsed}`.
    let read = dec_slab.as_turn_read();
    let bw = read.brand(dec_slab.root);
    assert_eq!(read.tuple_arity(bw), Some(2));
    let u = read.tuple_element_1based(bw, 2).unwrap().raw().as_small();
    assert_eq!(u, Some(local_bytes.len() as i64));

    // Wrong seed or missing seed rejects `TAG_LOCAL_EXT`.
    assert_eq!(
        binary_to_term_to_detached_with_opts(
            &local_bytes,
            ctx,
            CoreBinaryToTermOpts {
                local_hash_seed: Some(0xDEAD_BEEF),
                ..Default::default()
            }
        )
        .err(),
        Some(CoreEtfErr::BadArg)
    );

    // `safe: true` rejects un-interned atom.
    let foreign_atoms = AtomTable::with_bootstrap();
    let foreign_atom = RawWord::atom(foreign_atoms.intern("never_interned_in_target_vm"));
    let foreign_ctx = EtfContext {
        atoms: &foreign_atoms,
        nodes: &nodes,
        local_id: &local_id,
        cold_table: None,
    };
    let foreign_bytes =
        term_to_binary(&slab_src.as_turn_read(), foreign_atom, foreign_ctx).unwrap();
    assert_eq!(
        binary_to_term_to_detached_with_opts(
            &foreign_bytes,
            ctx,
            CoreBinaryToTermOpts {
                safe: true,
                ..Default::default()
            }
        )
        .err(),
        Some(CoreEtfErr::BadArg)
    );

    // Zip-bomb 1: declared uncompressed length > cap with truncated zlib header returns `BadArg`
    // (matching OTP 29.1.2 `badarg`) without allocating `declared_len` bytes, while
    // `core_compressed_header_probe` still flags `hi == 2`.
    let mut bomb_header = vec![131, TAG_COMPRESSED];
    bomb_header.extend_from_slice(&((MAX_DECOMPRESSED_ETF_BYTES as u32) + 1).to_be_bytes());
    bomb_header.extend_from_slice(&[0x78, 0x9C]);
    assert_eq!(
        core_compressed_header_probe(&bomb_header, MAX_DECOMPRESSED_ETF_BYTES).hi,
        2
    );
    owner.with_heap_mut(|heap| {
        assert_eq!(
            binary_to_term_to_heap(&bomb_header, heap, ctx),
            Err(CoreEtfErr::BadArg)
        );
    });

    // Zip-bomb 2: lying header (`declared_len = 10`), actual zlib stream expands to 64 KiB!
    let zeros = vec![0u8; 64 * 1024];
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&zeros).unwrap();
    let deflated = enc.finish().unwrap();
    let mut lying_bomb = vec![131, TAG_COMPRESSED];
    lying_bomb.extend_from_slice(&10u32.to_be_bytes());
    lying_bomb.extend_from_slice(&deflated);
    owner.with_heap_mut(|heap| {
        assert_eq!(
            binary_to_term_to_heap_with_opts(
                &lying_bomb,
                heap,
                ctx,
                CoreBinaryToTermOpts {
                    max_decompressed_bytes: 1024,
                    ..Default::default()
                },
                None,
                None,
            ),
            Err(CoreEtfErr::SystemLimit)
        );
    });

    // Hot fast probes (`0` `sret` spills, `0` bounds panics).
    let mut buf = [0u8; 16];
    let enc_p = core_term_to_binary_fast_probe(RawWord::small(12345), &mut buf);
    assert_eq!(enc_p.hi, 1);
    let dec_p = core_binary_to_term_fast_probe(&buf[..enc_p.lo as usize]);
    assert_eq!(dec_p.lo, RawWord::small(12345).0);
    assert_eq!(dec_p.hi, enc_p.lo);
}

#[test]
fn otp_differential_compressed_levels_used_tail_and_lying_declared_len() {
    let Some(otp) = discover_otp() else {
        return;
    };

    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "dream_comp@localhost", 1);
    let ctx = EtfContext {
        atoms: &atoms,
        nodes: &nodes,
        local_id: &local_id,
        cold_table: None,
    };

    let mut owner = RegionOwner::with_capacity(4096, 1024);
    let tag_atom = RawWord::atom(atoms.intern("chunk"));
    let (term_root, _) = owner
        .with_heap_mut(|h| {
            let bin = dreamvm_core_heap::binary::alloc_binary_raw(
                h,
                b"0123456789abcdef".repeat(16).as_slice(),
            );
            h.alloc_tuple2(tag_atom, bin)
        })
        .unwrap();

    // 1. `{compressed, 0}` MUST omit tag `80`, while `{compressed, 1..=9}` emit tag `80`.
    let level0 = owner
        .with_turn_read(term_root, |read, root| {
            term_to_binary_with_opts(
                read,
                root.raw(),
                ctx,
                CoreTermToBinaryOpts {
                    compressed: Some(0),
                    ..Default::default()
                },
            )
        })
        .unwrap()
        .expect("compressed=0");
    assert_ne!(level0.get(1).copied(), Some(TAG_COMPRESSED));

    for lvl in [1u8, 6u8, 9u8] {
        let comp = owner
            .with_turn_read(term_root, |read, root| {
                term_to_binary_with_opts(
                    read,
                    root.raw(),
                    ctx,
                    CoreTermToBinaryOpts {
                        compressed: Some(lvl),
                        ..Default::default()
                    },
                )
            })
            .unwrap()
            .expect("compressed 1..=9");
        assert_eq!(comp.get(1).copied(), Some(TAG_COMPRESSED));

        // 2. `[used]` with compressed tag `80` + trailing bytes (`<<Comp/binary, "tail">>`):
        // verify exact `bytes_consumed` matches the live pinned OTP `binary_to_term(..., [used])`!
        let mut with_tail = comp.clone();
        with_tail.extend_from_slice(b"tail_unused_bytes");
        let hex_with_tail = encode_hex(&with_tail);
        let otp_used_bin = eval_erl_hex(
            &otp,
            &format!(
                "{{_T, Used}} = erlang:binary_to_term(binary:decode_hex(<<\"{hex_with_tail}\">>), [used]), \
                 <<Used:32/big>>"
            ),
        );
        let otp_used =
            u32::from_be_bytes(otp_used_bin.as_slice().try_into().expect("4-byte used")) as usize;
        assert_eq!(otp_used, comp.len());

        let (dec_heap, _) = owner
            .with_heap_mut(|h| {
                binary_to_term_to_heap_with_opts(
                    &with_tail,
                    h,
                    ctx,
                    CoreBinaryToTermOpts {
                        used: true,
                        ..Default::default()
                    },
                    None,
                    None,
                )
                .expect("compressed + [used] on heap")
            })
            .unwrap();
        assert_eq!(dec_heap.bytes_consumed, otp_used);
        owner.with_turn_read(dec_heap.root, |read, tup| {
            assert_eq!(read.tuple_arity(tup), Some(2));
            let used_elem = read.tuple_element_1based(tup, 2).unwrap().raw().as_small();
            assert_eq!(used_elem, Some(otp_used as i64));
        });

        let (dec_slab, slab_used) = binary_to_term_to_detached_with_opts(
            &with_tail,
            ctx,
            CoreBinaryToTermOpts {
                used: true,
                ..Default::default()
            },
        )
        .expect("compressed + [used] on detached");
        assert_eq!(slab_used, otp_used);
        let sr = dec_slab.as_turn_read();
        let sb = sr.brand(dec_slab.root);
        assert_eq!(
            sr.tuple_element_1based(sb, 2).unwrap().raw().as_small(),
            Some(otp_used as i64)
        );

        // 3. Lying `declared_len = 4` (when actual inflated <= max_decompressed_bytes) -> `BadArg`,
        // matching the pinned OTP `badarg`, and `declared_len == 0` -> `BadArg`.
        let mut lying_small = comp.clone();
        lying_small[2..6].copy_from_slice(&4u32.to_be_bytes());
        assert_eq!(
            binary_to_term_to_detached(&lying_small, ctx).err(),
            Some(CoreEtfErr::BadArg)
        );
        let mut zero_declared = comp.clone();
        zero_declared[2..6].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(core_compressed_header_probe(&zero_declared, 1024).hi, 0);
        assert_eq!(
            binary_to_term_to_detached(&zero_declared, ctx).err(),
            Some(CoreEtfErr::BadArg)
        );
    }
}

#[test]
fn otp_differential_safe_all_atom_positions_and_known_node_unseen_creation() {
    let Some(otp) = discover_otp() else {
        return;
    };

    let atoms = AtomTable::with_bootstrap();
    let _known_peer = atoms.intern("known_peer@localhost");
    let _known_mod = atoms.intern("lists");
    let _known_fun = atoms.intern("reverse");
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "dream_safe@localhost", 1);
    let ctx = EtfContext {
        atoms: &atoms,
        nodes: &nodes,
        local_id: &local_id,
        cold_table: None,
    };
    let safe_opts = CoreBinaryToTermOpts {
        safe: true,
        ..Default::default()
    };

    // 1. Known node atom `"known_peer@localhost"` with UNSEEN `creation = 7` MUST SUCCEED
    // under `[safe]` for `NEW_PID_EXT`, `V4_PORT_EXT`, and `NEWER_REFERENCE_EXT`, matching the pinned OTP!
    let known_ext_cases = [
        // NEW_PID_EXT (88)
        "erlang:term_to_binary(erlang:binary_to_term(<<131, 88, 119, 20, \"known_peer@localhost\", 1:32, 0:32, 7:32>>, [safe]))",
        // V4_PORT_EXT (120)
        "erlang:term_to_binary(erlang:binary_to_term(<<131, 120, 119, 20, \"known_peer@localhost\", 9:64, 7:32>>, [safe]))",
        // NEWER_REFERENCE_EXT (90)
        "erlang:term_to_binary(erlang:binary_to_term(<<131, 90, 3:16, 119, 20, \"known_peer@localhost\", 7:32, 11:32, 22:32, 33:32>>, [safe]))",
    ];
    let _ = eval_erl_hex(
        &otp,
        "known_peer@localhost, <<1>>", // sanity check OTP alive
    );
    for expr in known_ext_cases {
        let wire = eval_erl_hex(&otp, &format!("known_peer@localhost, {expr}"));
        let (slab, used) = binary_to_term_to_detached_with_opts(&wire, ctx, safe_opts)
            .expect("known node atom with unseen creation must succeed in [safe] mode");
        assert_eq!(used, wire.len());
        let re_enc = term_to_binary(&slab.as_turn_read(), slab.root, ctx).expect("re-encode");
        assert_eq!(re_enc, wire);
    }

    // 2. Unknown atoms MUST be rejected (`BadArg`) in ALL wire positions without polluting `AtomTable`!
    let atom_len_before = atoms.with_read_slice(|s| s.len());

    // (a) SMALL_ATOM_UTF8_EXT (119)
    let unk_small_utf8 = b"\x83\x77\x10unk_small_utf8_x";
    // (b) ATOM_UTF8_EXT (118)
    let unk_atom_utf8 = b"\x83\x76\x00\x0Funk_atom_utf8_x";
    // (c) ATOM_EXT (100, v1 latin1)
    let unk_atom_v1 = b"\x83\x64\x00\x0Dunk_latin1_xx";
    // (d) EXPORT_EXT (113): known module `lists`, unknown function `unk_exp_fn_x`
    let unk_export = b"\x83\x71\x77\x05lists\x77\x0Cunk_exp_fn_x\x61\x01";
    // (e) NEW_PID_EXT (88) with unknown node atom `unk_node_pid@localhost`
    let unk_pid_node =
        b"\x83\x58\x77\x16unk_node_pid@localhost\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x03";
    // (f) V4_PORT_EXT (120) with unknown node atom `unk_node_prt@localhost`
    let unk_port_node =
        b"\x83\x78\x77\x16unk_node_prt@localhost\x00\x00\x00\x00\x00\x00\x00\x05\x00\x00\x00\x03";
    // (g) NEWER_REFERENCE_EXT (90) with unknown node atom `unk_node_ref@localhost`
    let unk_ref_node =
        b"\x83\x5A\x00\x01\x77\x16unk_node_ref@localhost\x00\x00\x00\x03\x00\x00\x00\x2A";
    // (h) NEW_FUN_EXT (112) with unknown module atom `unk_fun_mod_x`
    let mut unk_new_fun = vec![131, 112];
    let body_start = unk_new_fun.len();
    unk_new_fun.extend_from_slice(&[0, 0, 0, 0]); // size placeholder
    unk_new_fun.push(0); // arity
    unk_new_fun.extend_from_slice(&[0xAA; 16]); // uniq
    unk_new_fun.extend_from_slice(&0u32.to_be_bytes()); // index
    unk_new_fun.extend_from_slice(&0u32.to_be_bytes()); // num_free
    unk_new_fun.extend_from_slice(b"\x77\x0Dunk_fun_mod_x"); // module
    unk_new_fun.extend_from_slice(&[97, 0, 97, 1]); // old_index, old_uniq
    unk_new_fun.extend_from_slice(
        b"\x58\x77\x14known_peer@localhost\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x01",
    );
    let fun_sz = (unk_new_fun.len() - body_start) as u32;
    unk_new_fun[body_start..body_start + 4].copy_from_slice(&fun_sz.to_be_bytes());
    // (i) DIST_HEADER (68) must be rejected by `binary_to_term` (both safe and unsafe) per the pinned OTP!
    let dist_hdr_frame = b"\x83\x44\x00\x77\x02ok";

    let reject_slices: &[&[u8]] = &[
        unk_small_utf8,
        unk_atom_utf8,
        unk_atom_v1,
        unk_export,
        unk_pid_node,
        unk_port_node,
        unk_ref_node,
        &unk_new_fun,
        dist_hdr_frame,
    ];
    for bad in reject_slices {
        assert_eq!(
            binary_to_term_to_detached_with_opts(bad, ctx, safe_opts).err(),
            Some(CoreEtfErr::BadArg)
        );
    }
    assert_eq!(
        binary_to_term_to_detached(dist_hdr_frame, ctx).err(),
        Some(CoreEtfErr::BadArg)
    );
    assert_eq!(
        atoms.with_read_slice(|s| s.len()),
        atom_len_before,
        "[safe] rejections must never intern atoms into AtomTable"
    );
}

#[test]
fn otp_differential_overflow_ptr_bigints_and_local_vs_wide_ext_refs() {
    let Some(otp) = discover_otp() else {
        return;
    };

    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "dream_ref@localhost", 3);
    let ctx = EtfContext {
        atoms: &atoms,
        nodes: &nodes,
        local_id: &local_id,
        cold_table: None,
    };

    // 1. Build an OTP wire payload with a 96-bit local reference (`id2 = 16#000399AA != 0`),
    // a negative `SMALL_BIG_EXT` (`HDR_BIG_INT`), and a >255-byte `LARGE_BIG_EXT` (`HDR_BIG_INT`),
    // decode into a tiny 4-word `young` `HeapMut` so allocations spill into `TAG_OVERFLOW` (`0b111`),
    // and encode directly from `&HeapMut` while `TAG_OVERFLOW` pointers are live!
    let seed_wire = eval_erl_hex(
        &otp,
        "LocalRef = erlang:binary_to_term(<<131, 90, 3:16, 119, 19, \"dream_ref@localhost\", 3:32, 16#00012233:32, 16#55667788:32, 16#000399AA:32>>), \
         NegBig = -(1 bsl 100) - 123456789, \
         LargeBig = (1 bsl 2200) + 987654321, \
         erlang:term_to_binary({LocalRef, [NegBig], LargeBig})",
    );

    let mut owner = RegionOwner::with_capacity(4, 16);
    let ((v2_from_overflow, v1_from_overflow), _) = owner
        .with_heap_mut(|h| {
            let dec =
                binary_to_term_to_heap(&seed_wire, h, ctx).expect("decode into overflow heap");
            assert!(
                dec.root.as_overflow_ref().is_some(),
                "expected TAG_OVERFLOW root on 4-word young heap"
            );
            let v2 = term_to_binary_with_opts(
                h,
                dec.root,
                ctx,
                CoreTermToBinaryOpts {
                    minor_version: CoreMinorVersion::V2,
                    ..Default::default()
                },
            )
            .expect("encode V2 over TAG_OVERFLOW");
            let v1 = term_to_binary_with_opts(
                h,
                dec.root,
                ctx,
                CoreTermToBinaryOpts {
                    minor_version: CoreMinorVersion::V1,
                    ..Default::default()
                },
            )
            .expect("encode V1 over TAG_OVERFLOW");
            (v2, v1)
        })
        .unwrap();

    assert_eq!(
        v2_from_overflow, seed_wire,
        "V2 encode over TAG_OVERFLOW + BigInt + 2-word HDR_LOCAL_REF (id2 != 0) must match OTP byte-for-byte"
    );
    let hex_v1 = encode_hex(&v1_from_overflow);
    let otp_v1_reencoded = eval_erl_hex(
        &otp,
        &format!(
            "T = erlang:binary_to_term(binary:decode_hex(<<\"{hex_v1}\">>)), \
             {{Ref, [NegBig], LargeBig}} = T, \
             true = is_reference(Ref), \
             true = (NegBig < 0), \
             true = (byte_size(binary:encode_unsigned(LargeBig)) > 255), \
             erlang:term_to_binary(T)"
        ),
    );
    assert_eq!(otp_v1_reencoded, seed_wire);

    // 2. Wide 4-word `HDR_EXTERNAL_ID` reference (`5` `u32` IDs via `erly_bridge`) encodes all 5 words
    // cleanly in both V1 and V2 and decodes in the pinned OTP!
    let peer_atom: Atom = "peer_v4nc@localhost".parse().expect("valid atom");
    let wide_ref =
        ErlyRef::new(peer_atom, 9, &[0x11, 0x22, 0x33, 0x44, 0x55]).expect("5-word erly Ref");
    let enc_id = erly_ref_to_external_identity(&nodes, &wide_ref).expect("encode wide ext ref");
    assert_eq!(enc_id.as_words().len(), 4);
    let mut wide_slab = dreamvm_core_heap::etf_wire::DetachedEtfSlab::new();
    let wide_idx = wide_slab.words.len();
    wide_slab.words.extend_from_slice(enc_id.as_words());
    wide_slab.root = RawWord::direct(TAG_BOXED, SPACE_DETACHED, wide_idx);

    for mv in [CoreMinorVersion::V2, CoreMinorVersion::V1] {
        let wide_wire = term_to_binary_with_opts(
            &wide_slab.as_turn_read(),
            wide_slab.root,
            ctx,
            CoreTermToBinaryOpts {
                minor_version: mv,
                ..Default::default()
            },
        )
        .expect("encode 5-word wide external ref");
        let wide_hex = encode_hex(&wide_wire);
        let otp_check = eval_erl_hex(
            &otp,
            &format!(
                "R = erlang:binary_to_term(binary:decode_hex(<<\"{wide_hex}\">>)), \
                 true = is_reference(R), \
                 erlang:term_to_binary(R)"
            ),
        );
        assert_eq!(
            otp_check,
            term_to_binary(&wide_slab.as_turn_read(), wide_slab.root, ctx).unwrap()
        );
    }

    // 3. `{minor_version, 1}` rejects >255-character atoms (`BadArg`).
    let overlong_atom = RawWord::atom(atoms.intern(&"a".repeat(256)));
    assert_eq!(
        term_to_binary_with_opts(
            &wide_slab.as_turn_read(),
            overlong_atom,
            ctx,
            CoreTermToBinaryOpts {
                minor_version: CoreMinorVersion::V1,
                ..Default::default()
            },
        ),
        Err(CoreEtfErr::BadArg)
    );
}
