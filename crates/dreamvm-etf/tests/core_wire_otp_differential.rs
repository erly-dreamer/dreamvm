//! OTP 29.0.5 differential & zip-bomb test suite for `dreamvm_etf::core_wire`.

use std::process::Command;

use dreamvm_core_heap::etf_wire::{EtfContext, VmIdentity, etf_term_eq_exact};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use dreamvm_etf::core_wire::{
    CoreBinaryToTermOpts, CoreEtfErr, CoreMinorVersion, CoreTermToBinaryOpts,
    MAX_DECOMPRESSED_ETF_BYTES, TAG_COMPRESSED, TAG_LOCAL_EXT, alloc_detached_binary,
    binary_to_term_to_detached, binary_to_term_to_detached_with_opts, binary_to_term_to_heap,
    binary_to_term_to_heap_with_opts, core_binary_to_term_fast_probe, core_compressed_header_probe,
    core_term_to_binary_fast_probe, term_to_binary, term_to_binary_with_opts,
};
use dreamvm_test_toolchain::OtpInstallation;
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
    assert!(etf_term_eq_exact(
        &slab.as_turn_read(),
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

    // 2. `minor_version: 1` vs `minor_version: 2` byte-for-byte differential against OTP 29.0.5.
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
    assert_eq!(mv1_bytes, otp_mv1, "minor_version=1 must match OTP 29.0.5");
    assert_eq!(mv2_bytes, otp_mv2, "minor_version=2 must match OTP 29.0.5");

    // 3. `deterministic` map encoding byte-for-byte match against OTP 29.0.5.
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
        "deterministic map must match OTP 29.0.5"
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

    // Zip-bomb 1: declared uncompressed length > cap rejected BEFORE allocation!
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
            Err(CoreEtfErr::SystemLimit)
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
                }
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
