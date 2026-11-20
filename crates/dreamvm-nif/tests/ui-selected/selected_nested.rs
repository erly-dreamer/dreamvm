use std::sync::Arc;

use dreamvm_core_word::AtomTable;
use dreamvm_nif::{Decode, Encode, TurnByteScratch, TurnDecoder, encode_to_detached_slab};

#[derive(Debug, PartialEq, Eq, Encode, Decode)]
#[term(tuple)]
struct Envelope {
    sequence: u64,
    nested: Vec<Option<(u64, bool)>>,
}

fn assert_decode<T: for<'a> Decode<'a>>() {}

fn main() {
    assert_decode::<Envelope>();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let original = Envelope {
        sequence: 7,
        nested: vec![Some((11, true)), None],
    };
    let slab = encode_to_detached_slab(&original, Arc::clone(&atoms), None)
        .expect("selected nested derive encodes");
    let scratch = TurnByteScratch::new();
    let decoded: Envelope = slab
        .with_turn_read(&[], |read, root| {
            TurnDecoder::new(read, &atoms, &scratch).decode(root)
        })
        .expect("selected nested derive decodes");
    assert_eq!(decoded, original);
}
