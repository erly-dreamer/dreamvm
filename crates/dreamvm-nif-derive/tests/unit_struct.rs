//! Tagged unit structs use their unit constructor through the canonical codec.

use std::sync::Arc;

use dreamvm_core_word::AtomTable;
use dreamvm_nif::{
    Decode, Encode, TurnByteScratch, TurnDecoder, encode_to_detached_slab,
};

#[derive(Debug, PartialEq, Eq, Encode, Decode)]
#[term(tuple)]
struct Get;

#[test]
fn tagged_unit_struct_decodes_with_its_unit_constructor() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let slab = encode_to_detached_slab(&Get, Arc::clone(&atoms), None)
        .expect("unit struct encodes");
    let scratch = TurnByteScratch::new();
    let decoded = slab
        .with_turn_read(&[], |read, root| {
            let dec = TurnDecoder::new(read, &atoms, &scratch);
            Get::decode_beam(&dec, root)
        })
        .expect("unit struct decodes");
    assert_eq!(decoded, Get);
}
