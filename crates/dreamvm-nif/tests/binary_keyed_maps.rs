#![forbid(unsafe_code)]

//! Roundtrip encode/decode for `#[term(keys = "binary")]` derived structs and enums.

#![cfg(feature = "derive")]

use dreamvm_core_bif::RegionOwnerBifExt;
use dreamvm_core_heap::hamt::map_get_binary_in_turn;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord, TAG_OVERFLOW};
use dreamvm_nif::core_codec::CoreDecodeError;
use dreamvm_nif::{
    BeamDecode, BeamEncode, Bytes, HeapMutSink, TurnByteScratch, TurnDecoder, encode_to_bif_ctx,
};

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
#[term(keys = "binary")]
struct BinaryConfig {
    host: String,
    port: u16,
    #[term(default)]
    retries: u32,
}

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
#[term(keys = "binary")]
struct Nested {
    name: String,
    inner: InnerBin,
}

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
#[term(keys = "binary")]
struct InnerBin {
    value: i64,
}

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
enum MixedEvent {
    #[term(keys = "binary")]
    Data {
        payload: Bytes,
        seq: u64,
    },
    Status {
        code: i64,
    },
}

#[test]
fn binary_keyed_struct_roundtrip() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(4096, 256);

    let config = BinaryConfig {
        host: "localhost".to_owned(),
        port: 8080,
        retries: 3,
    };

    let (encoded, _) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            config.encode_beam(&mut sink).expect("encode BinaryConfig")
        })
        .unwrap();

    region
        .with_turn_read(encoded, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: BinaryConfig = dec.decode(bw).expect("decode BinaryConfig");
            assert_eq!(decoded, config);
        })
        .unwrap();
}

#[test]
fn binary_keyed_struct_default_field() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(4096, 256);

    let config = BinaryConfig {
        host: "h".to_owned(),
        port: 443,
        retries: 0,
    };

    let (encoded, _) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            config.encode_beam(&mut sink).expect("encode")
        })
        .unwrap();

    region
        .with_turn_read(encoded, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: BinaryConfig = dec.decode(bw).expect("decode");
            assert_eq!(decoded, config);
        })
        .unwrap();
}

#[test]
fn binary_keyed_nested_struct_roundtrip() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(8192, 512);

    let val = Nested {
        name: "test".to_owned(),
        inner: InnerBin { value: 42 },
    };

    let (encoded, _) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            val.encode_beam(&mut sink).expect("encode Nested")
        })
        .unwrap();

    region
        .with_turn_read(encoded, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: Nested = dec.decode(bw).expect("decode Nested");
            assert_eq!(decoded, val);
        })
        .unwrap();
}

#[test]
fn mixed_enum_binary_and_atom_keyed_variants() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(8192, 512);

    let data = MixedEvent::Data {
        payload: Bytes::from(vec![1, 2, 3]),
        seq: 100,
    };
    let status = MixedEvent::Status { code: 200 };

    let ((enc_data, enc_status), _) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            let d = data.encode_beam(&mut sink).expect("encode Data");
            let s = status.encode_beam(&mut sink).expect("encode Status");
            (d, s)
        })
        .unwrap();

    region
        .with_turn_read(enc_data, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: MixedEvent = dec.decode(bw).expect("decode Data");
            assert_eq!(decoded, data);
        })
        .unwrap();

    region
        .with_turn_read(enc_status, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: MixedEvent = dec.decode(bw).expect("decode Status");
            assert_eq!(decoded, status);
        })
        .unwrap();
}

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
#[term(keys = "binary")]
struct LargeMap {
    f00: u16,
    f01: u16,
    f02: u16,
    f03: u16,
    f04: u16,
    f05: u16,
    f06: u16,
    f07: u16,
    f08: u16,
    f09: u16,
    f10: u16,
    f11: u16,
    f12: u16,
    f13: u16,
    f14: u16,
    f15: u16,
    f16: u16,
    f17: u16,
    f18: u16,
    f19: u16,
    f20: u16,
    f21: u16,
    f22: u16,
    f23: u16,
    f24: u16,
    f25: u16,
    f26: u16,
    f27: u16,
    f28: u16,
    f29: u16,
    f30: u16,
    f31: u16,
    f32: u16,
    f33: u16,
}

#[test]
fn binary_keyed_hamt_promotion_roundtrip() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(65_536, 4096);

    let val = LargeMap {
        f00: 0,
        f01: 1,
        f02: 2,
        f03: 3,
        f04: 4,
        f05: 5,
        f06: 6,
        f07: 7,
        f08: 8,
        f09: 9,
        f10: 10,
        f11: 11,
        f12: 12,
        f13: 13,
        f14: 14,
        f15: 15,
        f16: 16,
        f17: 17,
        f18: 18,
        f19: 19,
        f20: 20,
        f21: 21,
        f22: 22,
        f23: 23,
        f24: 24,
        f25: 25,
        f26: 26,
        f27: 27,
        f28: 28,
        f29: 29,
        f30: 30,
        f31: 31,
        f32: 32,
        f33: 33,
    };

    let (encoded, _) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            val.encode_beam(&mut sink).expect("encode LargeMap")
        })
        .unwrap();

    region
        .with_turn_read(encoded, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: LargeMap = dec.decode(bw).expect("decode LargeMap");
            assert_eq!(decoded, val);
        })
        .unwrap();
}

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
#[term(keys = "binary")]
struct OptionalFields {
    required: String,
    maybe: Option<u64>,
}

#[test]
fn binary_keyed_option_none_roundtrip() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(4096, 256);

    let val = OptionalFields {
        required: "hi".to_owned(),
        maybe: None,
    };

    let (encoded, _) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            val.encode_beam(&mut sink).expect("encode OptionalFields")
        })
        .unwrap();

    region
        .with_turn_read(encoded, |read, bw| {
            assert_eq!(
                map_get_binary_in_turn(read, bw.raw(), b"maybe"),
                Ok(None),
                "None field must be absent from encoded map"
            );
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: OptionalFields = dec.decode(bw).expect("decode OptionalFields");
            assert_eq!(decoded, val);
        })
        .unwrap();
}

#[test]
fn binary_keyed_option_some_roundtrip() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(4096, 256);

    let val = OptionalFields {
        required: "hi".to_owned(),
        maybe: Some(42),
    };

    let (encoded, _) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            val.encode_beam(&mut sink).expect("encode OptionalFields")
        })
        .unwrap();

    region
        .with_turn_read(encoded, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: OptionalFields = dec.decode(bw).expect("decode OptionalFields");
            assert_eq!(decoded, val);
        })
        .unwrap();
}

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
#[term(keys = "binary")]
struct LongKeyNames {
    #[term(
        rename = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    )]
    renamed_long: u32,
    aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab:
        u32,
}

#[test]
fn binary_keyed_long_key_names_roundtrip() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(16_384, 1024);

    let val = LongKeyNames {
        renamed_long: 1,
        aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab: 2,
    };

    let (encoded, _) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            val.encode_beam(&mut sink).expect("encode LongKeyNames")
        })
        .unwrap();

    region
        .with_turn_read(encoded, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: LongKeyNames = dec.decode(bw).expect("decode LongKeyNames");
            assert_eq!(decoded, val);
        })
        .unwrap();
}

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
#[term(keys = "binary")]
enum ContainerBinaryKeys {
    Data {
        payload: Bytes,
        seq: u64,
    },
    #[term(keys = "atom")]
    Status {
        code: i64,
    },
}

#[test]
fn enum_container_binary_keys_with_atom_override() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(8192, 512);

    let data = ContainerBinaryKeys::Data {
        payload: Bytes::from(vec![1, 2]),
        seq: 10,
    };
    let status = ContainerBinaryKeys::Status { code: 200 };

    let ((enc_data, enc_status), _) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            let d = data.encode_beam(&mut sink).expect("encode Data");
            let s = status.encode_beam(&mut sink).expect("encode Status");
            (d, s)
        })
        .unwrap();

    region
        .with_turn_read(enc_data, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: ContainerBinaryKeys = dec.decode(bw).expect("decode Data");
            assert_eq!(decoded, data);
        })
        .unwrap();

    region
        .with_turn_read(enc_status, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: ContainerBinaryKeys = dec.decode(bw).expect("decode Status");
            assert_eq!(decoded, status);
        })
        .unwrap();
}

#[test]
fn binary_keyed_overflow_roundtrip() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(1, 0);

    let config = BinaryConfig {
        host: "x".to_owned(),
        port: 1,
        retries: 0,
    };

    region
        .with_bif_ctx(|ctx| {
            ctx.heap.young_top = 1;
            let encoded = encode_to_bif_ctx(&config, ctx, &atoms).expect("encode overflow");
            assert_eq!(encoded.raw(dreamvm_core_bif::BIF_RAW).tag(), TAG_OVERFLOW);
            let read = ctx.heap.turn_read();
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(&read, &atoms, &scratch).with_vm_atom_domain(7);
            let decoded: BinaryConfig = dec
                .decode(read.brand(encoded.raw(dreamvm_core_bif::BIF_RAW)))
                .expect("decode overflow");
            assert_eq!(decoded, config);
        })
        .unwrap();
}

#[derive(Debug, PartialEq, Eq, BeamDecode)]
#[term(keys = "binary")]
struct OnlyOptional {
    maybe: Option<u64>,
}

#[test]
fn binary_keyed_option_decode_from_corrupt_key_errs() {
    use dreamvm_core_heap::binary::alloc_binary_raw;
    use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
    use dreamvm_core_word::TAG_BOXED;
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(4096, 256);

    region
        .with_heap_mut(|hm| {
            let req_key = alloc_binary_raw(hm, b"required");
            let req_val = alloc_binary_raw(hm, b"ok");
            let ov = hm.overflow_mut();
            let corrupt_key_idx = ov.words.len();
            // Length 5 matches "maybe" so decoding `required` succeeds and the
            // optional `maybe: Option<u64>` lookup itself encounters the corruption.
            ov.words.push(RawWord::refc_bin_header(5));
            ov.words.push(RawWord(1u64 << 32));
            let corrupt_key = RawWord::overflow_ref(TAG_BOXED, corrupt_key_idx);

            let val = RawWord::small(42);
            let map =
                alloc_flatmap_pairs_raw(hm, &[(req_key, req_val), (corrupt_key, val)]).unwrap();
            let read = hm.turn_read();
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(&read, &atoms, &scratch).with_vm_atom_domain(7);
            let result: Result<OptionalFields, _> = dec.decode(read.brand(map));
            assert!(
                matches!(result, Err(CoreDecodeError::WrongType { .. })),
                "corrupt key on Option<T> field must produce WrongType, got {result:?}"
            );

            let only_opt_map = alloc_flatmap_pairs_raw(hm, &[(corrupt_key, val)]).unwrap();
            let read2 = hm.turn_read();
            let dec2 = TurnDecoder::new(&read2, &atoms, &scratch).with_vm_atom_domain(7);
            let result2: Result<OnlyOptional, _> = dec2.decode(read2.brand(only_opt_map));
            assert!(
                matches!(result2, Err(CoreDecodeError::WrongType { .. })),
                "corrupt key on all-Option struct must produce WrongType, got {result2:?}"
            );
        })
        .unwrap();
}

#[test]
fn binary_keyed_option_decode_from_corrupt_map_head_errs() {
    use dreamvm_core_heap::hamt::champ_header;
    use dreamvm_core_word::TAG_BOXED;
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(4096, 256);

    region
        .with_heap_mut(|hm| {
            let ov = hm.overflow_mut();
            let idx = ov.words.len();
            ov.words.push(champ_header(true, 0, 0));
            ov.words.push(RawWord::atom(7));
            let corrupt_map = RawWord::overflow_ref(TAG_BOXED, idx);
            let read = hm.turn_read();
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(&read, &atoms, &scratch).with_vm_atom_domain(7);
            let result: Result<OnlyOptional, _> = dec.decode(read.brand(corrupt_map));
            assert!(
                matches!(result, Err(CoreDecodeError::WrongType { .. })),
                "corrupt map head on all-Option struct must produce WrongType, got {result:?}"
            );
        })
        .unwrap();
}
